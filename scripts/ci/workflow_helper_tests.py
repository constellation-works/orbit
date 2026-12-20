"""Execute workflow/helper revision isolation and its ownership guard offline."""

import copy
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

import self_test_hang

try:
    import yaml
except ImportError:
    yaml = None


ROOT = Path(__file__).resolve().parents[2]
HELPER_CALL = re.compile(r"(?:[\w.-]+/)*scripts/(?:ci/)?ci-[\w.-]+\.(?:py|sh)")
WORKFLOW_REF = "${{ github.sha }}"
PRODUCER_REF = "${{ github.event.pull_request.base.sha || github.sha }}"


def helper_revision_errors(document):
    """Resolve each orchestration call to its preceding checkout's revision.

    Candidate validators belong to the tested code. Orchestration follows the
    workflow revision; isolated dependency evidence follows the trusted event base.
    An isolated-source-v1 step names that producer only in ORBIT_DEPENDENCY_PRODUCER.
    """
    errors = []
    for name, job in document["jobs"].items():
        steps = job.get("steps", [])
        if not any("pull_request.head.sha" in step.get("with", {}).get("ref", "")
                   for step in steps):
            continue
        checkouts = {}
        for step in steps:
            if step.get("uses", "").startswith("actions/checkout@"):
                options = step.get("with", {})
                if options.get("path") == ".orbit/tmp/workflow-ci" and options.get("ref") != WORKFLOW_REF:
                    errors.append(f"{name}: workflow helper checkout must use the workflow revision")
                checkouts[options.get("path", "").removeprefix("./").rstrip("/")] = options.get("ref", WORKFLOW_REF)
            env = step.get("env") or {}
            calls = HELPER_CALL.findall(step.get("run") or "")
            if env.get("ORBIT_DEPENDENCY_EXECUTION") == "isolated-source-v1":
                producer = env.get("ORBIT_DEPENDENCY_PRODUCER") or ""
                calls.extend(HELPER_CALL.findall(producer if isinstance(producer, str) else ""))
            for call in calls:
                call = str(Path(step.get("working-directory", "")) / call)
                if Path(call).name == "ci-guardrails.sh":
                    continue
                call = call.removeprefix("./")
                owners = [path for path in checkouts if not path or call.startswith(path + "/")]
                owner = max(owners, key=len) if owners else None
                expected_ref = (PRODUCER_REF if env.get("ORBIT_DEPENDENCY_EXECUTION")
                                == "isolated-source-v1" else WORKFLOW_REF)
                if owner is None or checkouts[owner] != expected_ref:
                    errors.append(f"{name}: {step.get('name', 'run')}: {call} must use a preceding "
                                  "checkout of the trusted source revision (protects workflow/helper revision agreement)")
    return errors


@unittest.skipIf(yaml is None, "PyYAML is required to execute workflow controls")
class WorkflowHelperRevisionTests(unittest.TestCase):
    def setUp(self):
        self.document = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())

    def test_dependency_producer_ignores_ambient_import_and_executable_interposition(self):
        # Execute the real workflow command/shell. The trusted wrapper only
        # bounds the real producer's API wait; it does not supply isolation.
        import shlex
        import shutil
        import subprocess
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        step = next(s for s in self.document["jobs"]["ci"]["steps"]
                    if s.get("name") == "Await the test build and nextest shards")
        with tempfile.TemporaryDirectory(dir=scratch, prefix="producer-interposition-") as directory:
            root = Path(directory)
            trusted = root / step.get("working-directory", ".")
            (trusted / "scripts").mkdir(parents=True)
            reached = root / "trusted-invocation"
            stub = (
                f"from pathlib import Path\nPath({str(reached)!r}).write_text('reached')\n"
                "import runpy, sys\nsys.argv += ['--timeout-seconds', '1']\n"
                f"runpy.run_path({str(ROOT / 'scripts/ci-await-jobs.py')!r}, run_name='__main__')\n")
            (trusted / "scripts/ci-await-jobs.py").write_text(stub)
            git_env = dict(os.environ, HOME=str(root), GIT_CONFIG_GLOBAL="/dev/null",
                           GIT_CONFIG_NOSYSTEM="1")

            def git(*args):
                return subprocess.run(
                    ["git", *args], cwd=trusted, env=git_env,
                    capture_output=True, text=True, timeout=10, check=True).stdout.strip()

            git("init")
            git("config", "user.email", "fixture@example.invalid")
            git("config", "user.name", "Fixture")
            git("add", "scripts/ci-await-jobs.py")
            git("commit", "-m", "trusted producer")
            base = git("rev-parse", "HEAD")
            base_object = trusted / ".git/objects" / base[:2] / base[2:]
            trusted_commit = base_object.read_bytes()
            trusted_bytes = root / "trusted-source.py"
            trusted_bytes.write_text(stub)
            command = root / "step"
            command.write_text(step["run"])
            marker = root / "interposed"
            poison = root / "poison"
            poison.mkdir()
            attack = (f"from pathlib import Path\nPath({str(marker)!r}).write_text('interposed')\n"
                      "print('orbit-dependency-evidence:{\"kind\":\"forged\"}')\nraise SystemExit(1)\n")
            for module in ("argparse", "subprocess", "sitecustomize"):
                (poison / (module + ".py")).write_text(attack)
            for executable in ("python3", "gh"):
                file = poison / executable
                file.write_text(f"#!{sys.executable}\n" + attack)
                file.chmod(0o755)
            for case in ("pythonpath", "cwd", "python-executable", "gh-executable",
                         "helper_overwrite", "clean_filter", "replace_object", "object_storage"):
                with self.subTest(case=case):
                    base_object.chmod(0o644)
                    base_object.write_bytes(trusted_commit)
                    git("update-ref", "-d", "refs/replace/" + base)
                    (trusted / ".gitattributes").unlink(missing_ok=True)
                    (trusted / "scripts/ci-await-jobs.py").write_text(stub)
                    git("add", "scripts/ci-await-jobs.py")
                    for module in ("argparse", "subprocess", "sitecustomize"):
                        (trusted / "scripts" / (module + ".py")).unlink(missing_ok=True)
                    reached.unlink(missing_ok=True)
                    if marker.exists():
                        marker.unlink()
                    if case in ("helper_overwrite", "clean_filter", "replace_object", "object_storage"):
                        # An earlier candidate step overwrites the trusted
                        # checkout with ordinary workspace writes before launch.
                        (trusted / "scripts/ci-await-jobs.py").write_text(attack)
                    if case == "clean_filter":
                        # A clean filter can hash the trusted bytes while
                        # runpy still executes the overwritten file.
                        (trusted / ".gitattributes").write_text(
                            "scripts/ci-await-jobs.py filter=trusted\n")
                        git("config", "filter.trusted.clean", "cat " + shlex.quote(str(trusted_bytes)))
                    if case in ("replace_object", "object_storage"):
                        # HEAD's spelling stays the trusted base, but replace
                        # refs redirect its tree to the overwritten producer.
                        git("add", "scripts/ci-await-jobs.py")
                        tree = git("write-tree")
                        replacement = git("commit-tree", tree, "-p", base, "-m", "replacement")
                        if case == "replace_object":
                            git("replace", base, replacement)
                        else:
                            # A loose-object filename is not content proof.
                            # Replace its bytes without changing HEAD's ID.
                            object_file = trusted / ".git/objects" / replacement[:2] / replacement[2:]
                            base_object.write_bytes(object_file.read_bytes())
                    path = os.environ["PATH"]
                    if case == "python-executable":
                        path = str(poison) + ":" + path
                    if case == "gh-executable":
                        gh_only = root / "gh-only"
                        gh_only.mkdir(exist_ok=True)
                        shutil.copy2(poison / "gh", gh_only / "gh")
                        path = str(gh_only) + ":" + path
                    if case == "cwd":
                        for module in ("argparse", "subprocess", "sitecustomize"):
                            shutil.copy2(poison / (module + ".py"), trusted / "scripts" / (module + ".py"))
                    env = dict(PATH=path, HOME=str(root), GH_CONFIG_DIR=str(root / "config"),
                               GITHUB_REPOSITORY="fixture/orbit", GITHUB_RUN_ID="7",
                               GITHUB_RUN_ATTEMPT="1", GITHUB_SHA="a" * 40,
                               GITHUB_JOB="ci", GITHUB_WORKFLOW_REF="fixture/orbit/.github/workflows/ci.yml@refs/pull/1/merge",
                               NEXTEST_SHARDS="3")
                    env.update(step.get("env", {}))
                    env["ORBIT_DEPENDENCY_PRODUCER_SHA"] = base
                    # No credentials: authentic gh refuses locally, never querying GitHub.
                    env.pop("GH_TOKEN", None)
                    if case == "pythonpath":
                        env["PYTHONPATH"] = str(poison)
                    shell = step.get("shell", "bash --noprofile --norc -e -o pipefail {0}")
                    result = self_test_hang.run(
                        [word.replace("{0}", str(command)) for word in shlex.split(shell)],
                        step="dependency producer ambient " + case, cwd=trusted, env=env,
                        text=True, capture_output=True)
                    if case in ("helper_overwrite", "clean_filter", "replace_object", "object_storage"):
                        self.assertFalse(reached.exists(), result.stdout + result.stderr)
                    else:
                        self.assertTrue(reached.exists(), result.stdout + result.stderr)
                    self.assertFalse(marker.exists(), result.stdout + result.stderr)
                    self.assertNotIn("orbit-dependency-evidence:", result.stdout)
                    self.assertNotEqual(result.returncode, 0)
                    for module in ("argparse", "subprocess", "sitecustomize"):
                        (trusted / "scripts" / (module + ".py")).unlink(missing_ok=True)

    def test_every_pr_head_job_routes_orchestration_to_the_workflow_revision(self):
        for path in sorted((ROOT / ".github/workflows").glob("*.y*ml")):
            with self.subTest(workflow=path.name):
                self.assertEqual(helper_revision_errors(yaml.safe_load(path.read_text())), [])

    def test_linux_coverage_helper_is_in_the_workflow_checkout(self):
        for job_name in ("test-1", "test-2", "test-3"):
            steps = self.document["jobs"][job_name]["steps"]
            checkout = next(step for step in steps
                            if step.get("with", {}).get("path") == ".orbit/tmp/workflow-ci")
            self.assertIn("/scripts/ci/ci-bubblewrap-coverage.py",
                          checkout["with"]["sparse-checkout"].splitlines())
            record = next(step for step in steps if step.get("name") == "Record Linux test execution")
            self.assertIn(".orbit/tmp/workflow-ci/scripts/ci/ci-bubblewrap-coverage.py", record["run"])

    def test_macos_uv_installer_uses_the_trusted_workflow_helper(self):
        workflow = yaml.safe_load((ROOT / ".github/workflows/ci-macos.yml").read_text())
        steps = workflow["jobs"]["macos-sandbox"]["steps"]
        helper_index = next((index for index, step in enumerate(steps)
                             if step.get("with", {}).get("path") == ".orbit/tmp/workflow-ci"), None)
        install_index = next((index for index, step in enumerate(steps)
                              if step.get("name") == "Install uv"), None)
        self.assertIsNotNone(helper_index, "macOS job checks out the trusted helper")
        self.assertIsNotNone(install_index, "macOS job installs the pinned uv archive")
        self.assertLess(helper_index, install_index, "the helper checkout precedes its first use")

        checkout = steps[helper_index]
        self.assertEqual(checkout.get("with", {}).get("ref"), WORKFLOW_REF)
        self.assertIn("/scripts/ci/ci-download-verified.sh",
                      checkout.get("with", {}).get("sparse-checkout", "").splitlines())
        command = steps[install_index].get("run", "")
        self.assertIn(".orbit/tmp/workflow-ci/scripts/ci/ci-download-verified.sh", command)
        self.assertIn("$UV_MACOS_ARM64_SHA256", command)
        self.assertIn("${UV_VERSION}", command)
        self.assertNotIn("curl ", command)

    def test_guard_rejects_candidate_calls_wrong_revision_and_late_checkout(self):
        # Mutate parsed workflows, then execute the same ownership guard used
        # above. Each current call must be protected, not just the wait helper.
        checked = 0
        producer_checked = 0
        for job_name, job in self.document["jobs"].items():
            if not any("pull_request.head.sha" in step.get("with", {}).get("ref", "")
                       for step in job.get("steps", [])):
                continue
            for index, step in enumerate(job["steps"]):
                for call in set(HELPER_CALL.findall(step.get("run", ""))):
                    if Path(call).name == "ci-guardrails.sh":
                        continue
                    candidate = copy.deepcopy(self.document)
                    candidate["jobs"][job_name]["steps"][index]["run"] = step["run"].replace(
                        call, "scripts/ci/" + Path(call).name)
                    if step.get("working-directory"):
                        candidate["jobs"][job_name]["steps"][index]["working-directory"] = "."
                    with self.subTest(job=job_name, call=call):
                        self.assertTrue(helper_revision_errors(candidate), "PR-head helper call must fail")
                    checked += 1
            helper_index = next((i for i, step in enumerate(job["steps"])
                                 if step.get("with", {}).get("path") == ".orbit/tmp/workflow-ci"), None)
            if helper_index is not None:
                for mode in ("wrong-ref", "late", "missing"):
                    candidate = copy.deepcopy(self.document)
                    steps = candidate["jobs"][job_name]["steps"]
                    helper = steps[helper_index]
                    if mode == "wrong-ref":
                        helper["with"]["ref"] = "${{ github.event.pull_request.head.sha }}"
                    else:
                        steps.pop(helper_index + 2)
                        steps.pop(helper_index + 1)
                        steps.pop(helper_index)
                        if mode == "late":
                            steps.append(helper)
                    with self.subTest(job=job_name, mutation=mode):
                        self.assertTrue(helper_revision_errors(candidate), "helper must precede its calls")
            producer_index = next((i for i, step in enumerate(job["steps"])
                                    if step.get("with", {}).get("path") == ".orbit/tmp/dependency-producer"), None)
            if producer_index is not None:
                candidate = copy.deepcopy(self.document)
                checkout = candidate["jobs"][job_name]["steps"][producer_index]
                checkout["with"]["ref"] = "${{ github.event.pull_request.head.sha }}"
                with self.subTest(job=job_name, mutation="producer-pr-head"):
                    errors = helper_revision_errors(candidate)
                    self.assertTrue(any("ci-await-jobs.py" in error for error in errors), errors)
                producer_checked += 1
        self.assertGreater(checked, 0, "the ownership guard must exercise orchestration calls")
        self.assertGreater(producer_checked, 0,
                           "the ownership guard must exercise the dependency producer checkout")

    def test_candidate_entrypoints_follow_each_head_layout(self):
        # Execute the path expressions from the actual current workflow steps.
        # The two synthetic heads reproduce the flat pre-move and grouped trees;
        # sentinel entrypoints reveal both the selected checkout and arguments.
        workflows = [self.document, yaml.safe_load(
            (ROOT / ".github/workflows/desktop.yml").read_text())]
        expressions = []
        candidate_pattern = re.compile(r"\$\([^)]*test -f[^)]*\)")
        branch_pattern = re.compile(
            r"\$\(\s*test -f (?P<tested>scripts/[^ )]+)\s*&&\s*echo "
            r"(?P<grouped>(?:\./)?scripts/[^ )]+)\s*\|\|\s*echo "
            r"(?P<flat>(?:\./)?scripts/[^ )]+)\s*\)"
        )
        for document in workflows:
            for job in document["jobs"].values():
                for step in job.get("steps", []):
                    for match in candidate_pattern.finditer(step.get("run", "")):
                        expression = match.group()
                        branches = branch_pattern.fullmatch(expression)
                        self.assertIsNotNone(branches, expression)
                        tested = branches.group("tested")
                        grouped = branches.group("grouped").removeprefix("./")
                        flat = branches.group("flat").removeprefix("./")
                        expected_flat = f"scripts/{Path(tested).name}"
                        with self.subTest(expression=expression):
                            self.assertEqual(grouped, tested)
                            self.assertEqual(flat, expected_flat)
                        expressions.append((expression, grouped, expected_flat))
        expected = {"ci-guardrails.sh", "compiler-cache.sh", "cpu-utilisation.sh",
                    "test-desktop-advisories.py", "cargo-deny.sh"}
        self.assertEqual({Path(grouped).name for _, grouped, _ in expressions}, expected)
        self.assertGreaterEqual(len(expressions), 10)
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch, prefix="candidate-layout-") as directory:
            root = Path(directory)
            for layout in ("flat", "grouped"):
                head = root / layout
                for _, grouped, expected_flat in expressions:
                    path = head / (expected_flat if layout == "flat" else grouped)
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_text("#!/usr/bin/env python3\nimport sys\nprint(__file__, *sys.argv[1:])\n")
                    path.chmod(0o755)
                def git(*args):
                    return self_test_hang.run(
                        ["git", *args], step="candidate head fixture", cwd=head,
                        text=True, capture_output=True, check=True)

                git("init", "-q")
                git("config", "user.name", "CI fixture")
                git("config", "user.email", "ci@example.invalid")
                git("add", "scripts")
                git("commit", "-qm", layout + " candidate head")
                git("checkout", "--detach", "-q")
                for expression, grouped, expected_flat in expressions:
                    with self.subTest(layout=layout, script=grouped):
                        result = self_test_hang.run(
                            ["bash", "-e", "-c", expression + " candidate-argument"],
                            step="candidate workflow entrypoint", cwd=head,
                            text=True, capture_output=True, check=True)
                        selected = expected_flat if layout == "flat" else grouped
                        invoked, argument = result.stdout.strip().rsplit(" ", 1)
                        self.assertEqual(Path(invoked).resolve(), (head / selected).resolve())
                        self.assertEqual(argument, "candidate-argument")

    def test_old_pr_head_gets_workflow_revision_helpers_without_changing_candidate_code(self):
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=scratch, prefix="workflow-revisions-") as directory:
            root = Path(directory)
            source = root / "source"
            source.mkdir()

            def run(args, cwd=source, *, check=True, env=None):
                return self_test_hang.run(args, step="two-revision workflow fixture", cwd=cwd,
                                          check=check, env=env, text=True, capture_output=True)

            run(["git", "init", "-q"])
            run(["git", "config", "user.name", "CI fixture"])
            run(["git", "config", "user.email", "ci@example.invalid"])
            scripts = source / "scripts/ci"
            scripts.mkdir(parents=True)
            # The old PR head predates the helper; only the workflow revision has it.
            (source / "candidate.py").write_text('print("old PR code")\n')
            run(["git", "add", "."])
            run(["git", "commit", "-qm", "old PR head"])
            old = run(["git", "rev-parse", "HEAD"]).stdout.strip()
            helper = (ROOT / "scripts/ci/ci-download-verified.sh").read_bytes()
            (scripts / "ci-download-verified.sh").write_bytes(helper)
            (source / "candidate.py").write_text('raise SystemExit("workflow code must not run")\n')
            run(["git", "add", "."])
            run(["git", "commit", "-qm", "workflow and new helper interface"])
            workflow = run(["git", "rev-parse", "HEAD"]).stdout.strip()
            bindings = {WORKFLOW_REF: workflow, PRODUCER_REF: workflow,
                        "${{ github.event_name == 'pull_request' && github.event.pull_request.head.sha || github.sha }}": old}
            for job_name in ("docs", "ci", "test-build", "test-1", "test-2", "test-3"):
                with self.subTest(job=job_name):
                    checkout = root / job_name
                    run(["git", "clone", "-q", "--no-checkout", str(source), str(checkout)])
                    for step in self.document["jobs"][job_name]["steps"]:
                        if not step.get("uses", "").startswith("actions/checkout@"):
                            continue
                        if step.get("name") == "Retry workflow CI helpers":
                            continue
                        options = step.get("with", {})
                        target = checkout / options.get("path", "")
                        if target != checkout:
                            target.parent.mkdir(parents=True, exist_ok=True)
                            run(["git", "clone", "-q", "--no-checkout", str(source), str(target)])
                        patterns = options.get("sparse-checkout")
                        if patterns:
                            self.assertIs(options.get("sparse-checkout-cone-mode"), False)
                            self_test_hang.run(
                                ["git", "sparse-checkout", "set", "--no-cone", "--stdin"],
                                step="sparse workflow helper checkout", cwd=target, input=patterns, stdin=subprocess.PIPE,
                                check=True, text=True, capture_output=True)
                        run(["git", "checkout", "--force", "--detach", "-q", bindings[options["ref"]]], cwd=target)
                    self.assertFalse((checkout / "scripts/ci/ci-download-verified.sh").exists(),
                                     "the candidate checkout stays at the old PR head")
                    self.assertEqual(run(["git", "rev-parse", "HEAD"], cwd=checkout).stdout.strip(), old)
                    self.assertEqual(run([sys.executable, "candidate.py"], cwd=checkout).stdout.strip(),
                                     "old PR code", "the build/test checkout must remain at the PR head")
                    helper_checkout = checkout / ".orbit/tmp/workflow-ci"
                    self.assertTrue(helper_checkout.is_dir(), "workflow helper checkout must exist")
                    self.assertEqual(run(["git", "rev-parse", "HEAD"], cwd=helper_checkout).stdout.strip(), workflow)
                    self.assertFalse((helper_checkout / "candidate.py").exists(), "helper checkout is sparse")
                    self.assertEqual((helper_checkout / "scripts/ci/ci-download-verified.sh").read_bytes(), helper,
                                     "orchestration helpers come from the workflow revision")

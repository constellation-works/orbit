#!/usr/bin/env python3
"""Execute PR-state and CI cache workflow controls offline."""

import atexit
import copy
import http.server
import json
import os
from pathlib import Path
import fnmatch
import re
import select
import self_test_hang
from guard_scratch import SCRATCH_ROOT
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import textwrap
import threading
import time
import unittest
from unittest import mock

from workflow_helper_tests import WorkflowHelperRevisionTests
from ci_cache_workflow_tests import CiDependencyCacheWorkflowTests
from self_test_hang_regression import assert_hang_group_identity

try:
    import yaml
except ImportError:
    yaml = None


ROOT = Path(__file__).resolve().parents[2]
RESPONSES = json.loads((ROOT / "scripts/fixtures/pr-state-responses.json").read_text())["responses"]

# util-linux `flock` in the two forms the workflow steps use: `flock FD` and
# `flock FILE COMMAND...`. It takes the same flock(2) lock.
FLOCK_STAND_IN = """\
import fcntl, os, subprocess, sys
target, command = sys.argv[1], sys.argv[2:]
descriptor = os.open(target, os.O_RDONLY | os.O_CREAT, 0o666) if command else int(target)
fcntl.flock(descriptor, fcntl.LOCK_EX)
if command:
    sys.exit(subprocess.run(command).returncode)
"""


def provide_flock():
    """The steps run on Linux runners; macOS does not ship `flock`."""
    if shutil.which("flock"):
        return
    directory = tempfile.mkdtemp(prefix="flock-stand-in-")
    atexit.register(shutil.rmtree, directory, ignore_errors=True)
    stand_in = Path(directory, "flock")
    stand_in.write_text(f"#!{sys.executable}\n{FLOCK_STAND_IN}")
    stand_in.chmod(0o755)
    os.environ["PATH"] = f"{directory}{os.pathsep}{os.environ['PATH']}"


# Before the classes: their skip conditions look for `flock` too.
provide_flock()


def evaluate(expression, event, state="", *, cancelled=False, dependency_skipped=False,
             success=True, bindings=None):
    """Evaluate the small expression subset used by these admission conditions.

    This is an offline condition fixture, not a GitHub Actions scheduler. The
    skipped-dependency rule still needs a status function to override implicit
    success(); model it for the non-PR case where the gate itself is skipped.
    """
    expression = expression.removeprefix("${{").removesuffix("}}").strip()
    if dependency_skipped and not re.search(r"(?:cancelled|always)\(\)", expression):
        return False
    expression = expression.replace("github.event_name", repr(event))
    expression = expression.replace("needs.pr-state.outputs.state", repr(state))
    for name, value in (bindings or {}).items():
        expression = expression.replace(name, repr(value))
    # A cache-save gate also requires a restore miss; model the miss so the
    # event half of the condition is what this fixture evaluates.
    expression = re.sub(r"steps\.[A-Za-z0-9_-]+\.outputs\.cache-hit", "'false'", expression)
    expression = expression.replace("success()", str(success))
    expression = expression.replace("cancelled()", str(cancelled)).replace("always()", "True")
    expression = expression.replace("&&", " and ").replace("||", " or ")
    expression = re.sub(r"!(?!=)", " not ", expression)
    return bool(eval(expression.strip(), {"__builtins__": {}},
                     {"contains": lambda search, item: item.lower() in search.lower()}))


SCOPE = "needs.scope.outputs.mode"


def scope_admits(name, job, mode):
    """Which jobs a ci.yml change scope admits: the scope job always runs, the
    docs job only for `docs`, and every other scoped job unless `docs` or
    `skip`. An empty mode (a failed or skipped scope job) admits the full run."""
    if name == "scope" or SCOPE not in job["if"]:
        return True
    if f"{SCOPE} == 'docs'" in job["if"]:
        return mode == "docs"
    return mode not in ("docs", "skip")


DISPATCH_ONLY = "github.event_name == 'workflow_dispatch'"
FAIL_SOFT_WORKFLOWS = {"ci.yml", "desktop.yml", "security-review-record.yml", "website-check.yml"}
# Their jobs run only on a labeled pull request or by hand, so they need no live
# state read, which would take a runner on every pull request.
MAC_WORKFLOWS = {"ci-macos.yml", "desktop-macos.yml"}


def event_admits(job, event):
    """A dispatch-only job, such as desktop.yml's release bundles, runs only on
    a manual run; every other job runs on each event its workflow handles."""
    return DISPATCH_ONLY not in job["if"] or event == "workflow_dispatch"


@unittest.skipIf(yaml is None, "PyYAML is required to inspect workflow steps")
class MacRunnerAdmissionTests(unittest.TestCase):
    """Mac runners serve requested checks only: a `mac-ci` pull request or a manual start."""

    JOBS = {("ci-macos.yml", "macos-clippy"): "macOS Clippy (informational)",
            ("ci-macos.yml", "macos-sandbox"): "macOS Sandbox",
            ("desktop-macos.yml", "check"): "Desktop check (macos-latest)"}
    # They serve a release itself, or the published package.
    RELEASE_WORKFLOWS = {"release.yml", "smoke-npm-install.yml"}

    def setUp(self):
        self.documents = {path.name: yaml.safe_load(path.read_text())
                          for path in (ROOT / ".github/workflows").glob("*.y*ml")}

    @staticmethod
    def resolve(expression, event, labels=()):
        """Evaluate the event-only expressions of the Mac workflows."""
        expression = expression.removeprefix("${{").removesuffix("}}").strip()
        for name, value in (("github.event.pull_request.labels.*.name", list(labels)),
                            ("github.event.pull_request.number", 42),
                            ("github.event_name", event),
                            ("github.run_id", 7)):
            expression = expression.replace(name, repr(value))
        expression = expression.replace("&&", " and ").replace("||", " or ")
        return eval(expression, {"__builtins__": {}},
                    {"contains": lambda search, item: item in search,
                     "format": lambda text, *values: text.format(*values)})

    def test_only_the_requested_checks_name_a_mac_runner(self):
        found = {(name, job_id): job["name"] for name, document in self.documents.items()
                 if name not in self.RELEASE_WORKFLOWS
                 for job_id, job in document["jobs"].items()
                 if "macos" in str(job.get("runs-on")) or "macos" in str(job.get("strategy"))}
        self.assertEqual(found, self.JOBS)
        for name in MAC_WORKFLOWS:
            events = self.documents[name][True]
            self.assertEqual(set(events), {"pull_request", "workflow_dispatch"})
            # An event for any other label would add skipped jobs that stand
            # over a failed result of the same commit.
            self.assertEqual(events["pull_request"]["types"], ["opened", "synchronize", "reopened"])

    def test_only_the_label_or_a_manual_start_admits_the_jobs(self):
        for event, labels, admitted, group in (
            ("workflow_dispatch", (), True, "run-7"),
            ("pull_request", (), False, "pr-42"),
            ("pull_request", ("docs", "mac-ci-later"), False, "pr-42"),
            ("pull_request", ("docs", "mac-ci"), True, "pr-42"),
        ):
            for name, job_id in self.JOBS:
                with self.subTest(workflow=name, job=job_id, event=event, labels=labels):
                    document = self.documents[name]
                    self.assertEqual(self.resolve(document["jobs"][job_id]["if"], event, labels), admitted)
                    concurrency = document["concurrency"]["group"].removeprefix("${{ github.workflow }}-")
                    self.assertEqual(self.resolve(concurrency, event, labels), group)


@unittest.skipIf(yaml is None, "PyYAML is required to inspect workflow steps")
class ReleasePreflightOrderingTests(unittest.TestCase):
    def test_helper_checkouts_precede_candidate_release_preflight(self):
        jobs = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())["jobs"]
        for job, helper_paths in (("docs", (".orbit/tmp/workflow-ci",)),
                                  ("ci", (".orbit/tmp/workflow-ci", ".orbit/tmp/dependency-producer"))):
            with self.subTest(job=job):
                steps = jobs[job]["steps"]
                preflights = [i for i, step in enumerate(steps)
                              if step.get("name") == "Validate release preparation notes"]
                self.assertEqual(len(preflights), 1)
                preflight = preflights[0]
                candidate = [i for i, step in enumerate(steps)
                             if step.get("uses", "").startswith("actions/checkout@")
                             and step.get("with", {}).get("ref") ==
                             "${{ github.event_name == 'pull_request' && github.event.pull_request.head.sha || github.sha }}"]
                self.assertEqual(len(candidate), 1)
                self.assertLess(candidate[0], preflight)
                for path in helper_paths:
                    helpers = [i for i, step in enumerate(steps)
                               if step.get("uses", "").startswith("actions/checkout@")
                               and step.get("with", {}).get("path") == path]
                    self.assertEqual(len(helpers), 2 if path.endswith("workflow-ci") else 1, path)
                    self.assertLess(candidate[0], helpers[0], path)
                    self.assertLess(helpers[-1], preflight, path)
                    self.assertNotIn("if", steps[helpers[0]])
                self.assertIn('./scripts/release/changelog-release-notes.sh "$version" --commit HEAD',
                              steps[preflight]["run"])


@unittest.skipIf(yaml is None, "PyYAML is required to inspect workflow steps")
class CheckoutCredentialTests(unittest.TestCase):
    """No ci.yml checkout leaves the job token in the working copy's git configuration."""

    @staticmethod
    def checkouts_keeping_token(jobs):
        return [f"{name}: {step.get('name', step.get('uses'))}"
                for name, job in jobs.items()
                for step in job.get("steps", [])
                if step.get("uses", "").startswith("actions/checkout@")
                and step.get("with", {}).get("persist-credentials") is not False]

    def test_every_ci_checkout_sets_persist_credentials_false(self):
        jobs = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())["jobs"]
        checkouts = [step for job in jobs.values() for step in job.get("steps", [])
                     if step.get("uses", "").startswith("actions/checkout@")]
        self.assertGreaterEqual(len(checkouts), 10, "the detector must see every ci.yml checkout")
        self.assertEqual(self.checkouts_keeping_token(jobs), [])

    def test_a_planted_checkout_that_keeps_the_token_is_reported(self):
        jobs = copy.deepcopy(yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())["jobs"])
        producer = next(step for step in jobs["ci"]["steps"]
                        if step.get("with", {}).get("path") == ".orbit/tmp/dependency-producer")
        del producer["with"]["persist-credentials"]
        self.assertEqual(self.checkouts_keeping_token(jobs),
                         ["ci: Check out dependency evidence producer"])


@unittest.skipIf(yaml is None, "PyYAML is required")
class HelperRetryTests(unittest.TestCase):
    def assert_retry(self, steps):
        indices = [i for i, step in enumerate(steps)
                   if step.get("with", {}).get("path") == ".orbit/tmp/workflow-ci"]
        self.assertEqual(len(indices), 2)
        first, second = (steps[i] for i in indices)
        self.assertEqual(indices[1], indices[0] + 2)
        self.assertEqual(first.get("id"), "workflow_ci_first")
        self.assertIs(first.get("continue-on-error"), True)
        self.assertNotIn("if", first)
        condition = "${{ steps.workflow_ci_first.outcome == 'failure' }}"
        cleanup = steps[indices[0] + 1]
        self.assertEqual(cleanup.get("if"), condition)
        self.assertIn("shutil.rmtree(p)", cleanup.get("run", ""))
        self.assertEqual(second.get("if"), condition)
        self.assertNotIn("continue-on-error", second)
        self.assertEqual(second.get("id"), "workflow_ci_retry")
        final_cleanup = steps[indices[1] + 1]
        self.assertEqual(final_cleanup.get("if"), "${{ always() && steps.workflow_ci_retry.outcome == 'failure' }}")
        self.assertIn("shutil.rmtree(p)", final_cleanup.get("run", ""))
        self.assertEqual(first["with"], second["with"])
        for step in (first, second):
            self.assertTrue(step.get("uses", "").startswith("actions/checkout@"))
            self.assertIn(step.get("timeout-minutes"), (1, 2, 3, 4))
            self.assertEqual(step["with"].get("ref"), "${{ github.sha }}")
            self.assertIs(step["with"].get("persist-credentials"), False)
        for step in steps[:indices[1]]:
            self.assertNotIn("scripts/release/changelog-release-notes.sh", step.get("run", ""))
            self.assertNotIn("scripts/release/cargo-deny.sh", step.get("run", ""))

    def test_retry_contract_and_planted_violations(self):
        for filename in ("ci.yml", "ci-macos.yml", "desktop.yml"):
            document = yaml.safe_load((ROOT / ".github/workflows" / filename).read_text())
            for job in document["jobs"].values():
                steps = job.get("steps", [])
                indices = [i for i, step in enumerate(steps)
                           if step.get("with", {}).get("path") == ".orbit/tmp/workflow-ci"]
                if not indices:
                    continue
                with self.subTest(workflow=filename, job=job.get("name")):
                    self.assert_retry(steps)
                    for mutation in ("no_retry", "no_bound", "wrong_ref", "credentials", "soft_failure", "late", "no_cleanup"):
                        mutated = copy.deepcopy(steps)
                        a, b = indices
                        if mutation == "no_retry": mutated.pop(b)
                        elif mutation == "no_bound": mutated[b].pop("timeout-minutes")
                        elif mutation == "wrong_ref": mutated[b]["with"]["ref"] = "${{ github.event.pull_request.head.sha }}"
                        elif mutation == "credentials": mutated[b]["with"]["persist-credentials"] = True
                        elif mutation == "soft_failure": mutated[b]["continue-on-error"] = True
                        elif mutation == "late": mutated.insert(b, {"run": "scripts/release/changelog-release-notes.sh"})
                        elif mutation == "no_cleanup": mutated[a + 1]["run"] = "true"
                        with self.subTest(mutation=mutation), self.assertRaises(AssertionError):
                            self.assert_retry(mutated)


@unittest.skipIf(yaml is None, "PyYAML not installed; the workflow guard skips locally without it")
class PrStateWorkflowTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(dir=SCRATCH_ROOT, prefix="pr-state-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.output = self.root / "output"
        self.credentials = self.root / "credentials.json"
        self.requests = []
        self.response = {}
        self.api_status = 200
        fixture = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def do_GET(self):
                fixture.requests.append({"method": self.command, "path": self.path})
                # A bodyless gateway failure preserves the no-output failure
                # case; successful malformed payloads are separate controls.
                body = b"" if fixture.api_status == 503 else json.dumps(fixture.response).encode()
                self.send_response(fixture.api_status)
                if fixture.api_status == 403:
                    self.send_header("X-RateLimit-Remaining", "0")
                self.send_header("Content-Type", "application/json")
                self.end_headers()
                self.wfile.write(body)

            do_POST = do_PATCH = do_DELETE = do_GET

            def log_message(self, *args):
                pass

        server = http.server.HTTPServer(("127.0.0.1", 0), Handler)
        thread = threading.Thread(target=server.serve_forever, kwargs={"poll_interval": 0.01})
        thread.start()

        def close_server():
            server.shutdown()
            server.server_close()
            thread.join()

        self.addCleanup(close_server)
        real_gh = shutil.which("gh")
        self.assertIsNotNone(real_gh, "the offline fixture requires the GitHub CLI used by the workflow")
        # Redirect only the transport endpoint; real gh handles placeholders,
        # method selection, JSON projection and errors, and real Bash executes.
        gh = self.root / "gh"
        gh.write_text("""#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
Path(os.environ["FIXTURE_CREDENTIALS"]).write_text(json.dumps({"token": os.environ.get("GH_TOKEN")}))
args = [os.environ["FIXTURE_ENDPOINT"] + arg if arg.startswith("repos/") else arg
        for arg in sys.argv[1:]]
os.execv(os.environ["FIXTURE_GH"], [os.environ["FIXTURE_GH"], *args])
""")
        gh.chmod(0o755)
        self.fixture_env = {"FIXTURE_GH": real_gh,
                            "FIXTURE_CREDENTIALS": str(self.credentials),
                            "FIXTURE_ENDPOINT": f"http://127.0.0.1:{server.server_port}/"}
        self.workflows = {}
        for path in sorted((ROOT / ".github/workflows").glob("*.y*ml")):
            document = yaml.safe_load(path.read_text())
            # YAML 1.1 reads the unquoted Actions key `on` as True.
            if ("pull_request" in document.get("on", document.get(True, {}))
                    and path.name not in MAC_WORKFLOWS):
                self.workflows[path.name] = document
        self.assertTrue(self.workflows, "the fixture must exercise PR workflows")
        # Frozen original runs cannot acquire the new command by rewriting
        # today's workflows. Execute the historical source through real gh,
        # jq and Bash as well as the projected command.
        legacy = ROOT / "crates/orbit-engine/tests/engine/pr_landing/infrastructure/fixtures/legacy-codeql.yml"
        self.workflows["legacy-codeql"] = yaml.safe_load(legacy.read_text())

    def run_gate(self, gate, response, *, api_status=200, event_state="open", event_merged=False):
        self.output.write_text("")
        self.response = response
        self.api_status = api_status
        self.requests.clear()
        self.credentials.write_text("{}")
        step = gate["steps"][0]
        bindings = {"${{ github.token }}": "offline-token",
                    "${{ github.event.pull_request.number }}": "42",
                    "${{ github.event.pull_request.state }}": event_state,
                    "${{ github.event.pull_request.merged }}": str(event_merged).lower(),
                    "${{ github.repository }}": "fixture/repository"}
        event = self.root / "event.json"
        event.write_text(json.dumps({"pull_request": {
            "number": 42, "state": event_state, "merged": event_merged, "changed_files": 1}}))
        env = dict(PATH=f"{self.root}:{os.environ['PATH']}", LANG="C",
                   HOME=str(self.root), GH_CONFIG_DIR=str(self.root / "gh-config"),
                   GITHUB_REPOSITORY="fixture/repository", GITHUB_OUTPUT=str(self.output),
                   GITHUB_EVENT_PATH=str(event),
                   **self.fixture_env)
        env.update({key: bindings.get(value, value) for key, value in step["env"].items()})
        script = step["run"]
        for expression, value in bindings.items():
            script = script.replace(expression, value)
        result = self_test_hang.run(
            [step["shell"], "-e", "-o", "pipefail", "-c", script],
            step=str(step.get("id") or "pr-state"),
            cwd=self.root, env=env, text=True, capture_output=True)
        self.assertEqual(self.requests, [{"method": "GET", "path": "/repos/fixture/repository/pulls/42"}],
                         "each gate must make exactly one read of the bound pull request")
        self.assertEqual(json.loads(self.credentials.read_text()), {"token": "offline-token"})
        outputs = dict(line.split("=", 1) for line in self.output.read_text().splitlines())
        self.gate_outputs = outputs
        # Follow the actual step-to-job output binding consumed by needs.
        binding = gate["outputs"]["state"]
        match = re.fullmatch(r"\$\{\{ steps\.([\w-]+)\.outputs\.([\w-]+) \}\}", binding)
        self.assertIsNotNone(match, "gate must publish its actual step output")
        self.assertEqual(match[1], step["id"])
        return result, outputs.get(match[2], "")

    def assert_admission(self, document, event, state, expected, *, cancelled=False, mode="full"):
        for name, job in document["jobs"].items():
            if name == "pr-state":
                continue
            with self.subTest(job=name, event=event, state=state, cancelled=cancelled, mode=mode):
                needs = job.get("needs", [])
                if isinstance(needs, str):
                    needs = [needs]
                self.assertIn("pr-state", needs, "build jobs must wait for live PR state")
                self.assertEqual(evaluate(job["if"], event, state, cancelled=cancelled,
                                          dependency_skipped=event != "pull_request",
                                          bindings={SCOPE: mode}),
                                 expected and scope_admits(name, job, mode) and event_admits(job, event))

    def test_live_states_admit_open_and_skip_merged_or_closed_jobs(self):
        for name, document in self.workflows.items():
            gate = document["jobs"]["pr-state"]
            with self.subTest(workflow=name):
                self.assertTrue(evaluate(gate["if"], "pull_request"))
                self.assertEqual(gate["permissions"], {"pull-requests": "read"})
                self.assertEqual(gate["runs-on"], "ubuntu-latest")
                self.assertLessEqual(gate["timeout-minutes"], 2)
                self.assertEqual(len(gate["steps"]), 1, "gate must run without checking out PR code")
            for state, response in RESPONSES.items():
                with self.subTest(workflow=name, response=state):
                    result, output = self.run_gate(gate, response)
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(output, state)
                    self.assert_admission(document, "pull_request", output, state == "open")
                    print(f"{name}: live {state} -> build jobs {'admitted' if state == 'open' else 'skipped'}")

    def test_non_pr_events_skip_gate_and_admit_existing_jobs(self):
        for name, document in self.workflows.items():
            for event in document.get("on", document.get(True, {})):
                if event == "pull_request":
                    continue
                with self.subTest(workflow=name, event=event):
                    self.assertFalse(evaluate(document["jobs"]["pr-state"]["if"], event))
                    self.assert_admission(document, event, "", True)
                    self.assert_admission(document, event, "", False, cancelled=True)
                    print(f"{name}: {event} -> gate skipped, build jobs admitted")

    def test_api_errors_keep_fail_soft_jobs_admitted_without_stale_state(self):
        for name, document in self.workflows.items():
            failures = [(RESPONSES["open"], 503), ({"message": "API rate limit exceeded"}, 403),
                        ({}, 200), ({"state": "unexpected", "merged": False}, 200)]
            if name in FAIL_SOFT_WORKFLOWS:
                # gh can project a response body before reporting HTTP failure;
                # the fallback must discard even a partial open projection.
                failures.append((dict(RESPONSES["open"], changed_files=1), 502))
                failures.append((None, 204))
            for response, status in failures:
                for event_state, event_merged in (("open", False), ("closed", False), ("closed", True)):
                    with self.subTest(workflow=name, response=response, status=status,
                                      event_state=event_state, event_merged=event_merged):
                        result, output = self.run_gate(document["jobs"]["pr-state"], response,
                                                       api_status=status, event_state=event_state,
                                                       event_merged=event_merged)
                        if name in FAIL_SOFT_WORKFLOWS:
                            self.assertEqual(result.returncode, 0, result.stderr)
                            self.assertEqual(output, "unknown", "stale event state must not decide admission")
                            self.assertEqual(self.gate_outputs.get("changed_files"), "")
                            self.assert_admission(document, "pull_request", output, True)
                        else:
                            self.assertNotEqual(result.returncode, 0)
                            self.assertEqual(output, "")
                            self.assert_admission(document, "pull_request", output, False)

    def test_live_read_reuses_only_numeric_changed_file_counts(self):
        for name in FAIL_SOFT_WORKFLOWS:
            for count, expected in ((2, "2"), (0, "0"), (None, ""),
                                    ("1\nstate=closed", ""), ({"state": "closed"}, "")):
                with self.subTest(workflow=name, count=count):
                    result, state = self.run_gate(self.workflows[name]["jobs"]["pr-state"],
                                                  dict(RESPONSES["open"], changed_files=count))
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertEqual(state, "open")
                    self.assertEqual(self.gate_outputs, {"state": "open", "changed_files": expected},
                                     "the reused count cannot inject a PR-state output binding")


@unittest.skipIf(yaml is None, "PyYAML is required to execute workflow controls")
class CiCacheWorkflowTests(unittest.TestCase):
    """Execute the ordinary CI cache contract, without network or cache uploads."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(dir=SCRATCH_ROOT, prefix="compiler-workflow-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.document = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())
        # The namespace regression's sccache setup runs in the guardrails job.
        self.job = self.document["jobs"]["guardrails"]
        self.steps = {step["id"]: step for step in self.job["steps"] if "id" in step}
        self.output = self.root / "output"
        self.envfile = self.root / "env"
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.env = dict(PATH=f"{self.bin}:{os.environ['PATH']}", HOME=str(self.root / "home"),
                        GITHUB_OUTPUT=str(self.output), GITHUB_ENV=str(self.envfile),
                        RUNNER_TEMP=str(self.root / "runner temp"))

    def write(self, name, text, *, executable=False):
        path = self.root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        if executable:
            path.chmod(0o755)
        return path

    def run_step(self, step, timeout=None):
        self.output.write_text("")
        self.envfile.write_text("")
        result = self_test_hang.run(
            ["bash", "-e", "-c", step["run"]],
            step=str(step.get("id") or step.get("name") or "workflow step"),
            cwd=self.root, env=self.env, text=True, capture_output=True, timeout=timeout)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        outputs = dict(line.split("=", 1) for line in self.output.read_text().splitlines())
        exports = dict(line.split("=", 1) for line in self.envfile.read_text().splitlines())
        return outputs, exports, result.stdout

    def test_pull_requests_restore_caches_without_writing_them(self):
        # PR heads are untrusted input: no cache a PR run writes may reach a
        # later run, so only pushes (main and agent-main) save.
        writers = []
        for name, job in self.document["jobs"].items():
            for step in job.get("steps", []):
                uses = step.get("uses", "")
                if uses.startswith("Swatinem/rust-cache@"):
                    condition = step.get("with", {}).get("save-if")
                    self.assertIsNotNone(condition, f"{name}: rust-cache saves on every event unless save-if limits it")
                    if step.get("with", {}).get("lookup-only"):
                        self.assertIs(condition, False, "cache lookups must never save, including after a miss")
                        continue
                elif uses.startswith("actions/cache/save@"):
                    condition = step.get("if")
                    self.assertIsNotNone(condition, f"{name}: an unconditional cache save runs on pull requests")
                else:
                    self.assertFalse(uses.startswith("actions/cache@"),
                                     f"{name}: actions/cache saves in its post step on every event; "
                                     "use actions/cache/restore with a push-only actions/cache/save")
                    continue
                writers.append(name)
                for event in ("push", "pull_request", "pull_request_target", "workflow_dispatch", "schedule"):
                    with self.subTest(job=name, event=event):
                        self.assertEqual(evaluate(condition, event), event == "push")
        self.assertEqual(set(writers), {"apple-target", "ci", "docs", "guardrails", "test-1", "test-2",
                                                "test-3", "test-build", "test-extra", "test-partition-2",
                                                "test-partition-6", "test-partition-7", "test-partition-8",
                                                "test-partition-9", "test-partition-10", "test-partition-11", "test-partition-12", "test-partition-13"})
        self.assertEqual(self.document.get("on", self.document.get(True, {}))["push"]["branches"], ["main", "agent-main"],
                         "push-only saves are trusted only while pushes come from protected branches")

    def test_namespace_regression_install_or_ordinary_rustc_fallback(self):
        # Execute setup against an installer transport fixture. Existing public
        # wrapper tests separately execute rustc fallback and argv preservation.
        self.write("scripts/build/compiler-cache.sh", '''#!/bin/sh
set -eu
[ "$*" = 'setup --install' ]
exit "${FIXTURE_INSTALL_EXIT:-0}"
''', executable=True)
        self.write("home/.cargo/bin/sccache", '''#!/bin/sh
set -eu
[ "$1" = --version ] || exit 9
exit "${FIXTURE_VERSION_EXIT:-0}"
''', executable=True)
        step = self.steps["compiler-setup"]
        for install_exit, version_exit, expected in (("0", "0", "true"), ("1", "0", "false"), ("0", "1", "false")):
            with self.subTest(install_exit=install_exit, version_exit=version_exit):
                self.env.update(FIXTURE_INSTALL_EXIT=install_exit, FIXTURE_VERSION_EXIT=version_exit)
                outputs, exports, log = self.run_step(step)
                self.assertEqual(outputs["ready"], expected)
                self.assertEqual(exports.get("ORBIT_COMPILER_CACHE"), "0" if expected == "false" else None)
                self.assertRegex(log, r"compiler_cache_setup_seconds=\d+")
                self.assertEqual(exports["ORBIT_COMPILER_CACHE_BIN"], str(self.root / "home/.cargo/bin/sccache"))

    def _run_bubblewrap_step(self, fake_bwrap):
        step = next(step for step in self.job["steps"]
                    if step.get("name", "").startswith("Prepare and probe Bubblewrap"))
        # The step hardcodes the trusted path; point the test copy at the
        # fixture binary so the initial probe outcome is host-independent.
        helper = (ROOT / "scripts/ci/ci-probe-bubblewrap.sh").read_text()
        self.write(".orbit/tmp/workflow-ci/scripts/ci/ci-probe-bubblewrap.sh",
                   helper.replace("/usr/bin/bwrap", str(fake_bwrap)))
        return self_test_hang.run(
            ["bash", "-e", "-c", step["run"]],
            step="bubblewrap-probe", cwd=self.root, env=self.env,
            text=True, capture_output=True)

    def _bubblewrap_timings(self, output):
        matches = re.findall(
            r"bubblewrap_setup_seconds=(\d+) package_seconds=(\d+) probe_seconds=(\d+)",
            output)
        self.assertTrue(matches, f"setup timing line missing from:\n{output}")
        return tuple(int(value) for value in matches[-1])

    def test_bubblewrap_apt_failure_reports_elapsed_package_seconds(self):
        self.write("bin/sudo", "#!/bin/sh\nexec \"$@\"\n", executable=True)
        # apt_phase recovers dpkg between its two attempts. Without this
        # fixture the step runs the host's real dpkg through the sudo
        # fixture (no elevation), which fails at once, and recover_dpkg
        # retries it until its 60s deadline -- twice in this test, for
        # about 120s that measures nothing. The retry test below covers
        # recovery semantics with its own stateful dpkg fixture.
        self.write("bin/dpkg", """#!/bin/sh
[ "$*" = '--configure -a' ] || exit 2
exit 0
""", executable=True)
        # A fetch failure is transient, so apt_phase retries once: two
        # attempts sleeping 2s each consume about 4s of package time.
        self.write("bin/apt-get",
                   "#!/bin/sh\nsleep 2\necho 'Failed to fetch fixture archive' >&2\nexit 1\n",
                   executable=True)
        fake_bwrap = self.write("fake-bwrap", """#!/bin/sh
case "$1" in
  --help) echo 'usage: fake bwrap' ;;
  --version) echo 'bubblewrap fixture' ;;
  *) echo 'fake bwrap failure' >&2; exit 1 ;;
esac
exit 0
""", executable=True)
        result = self._run_bubblewrap_step(fake_bwrap)
        output = result.stdout + result.stderr
        self.assertNotEqual(result.returncode, 0, output)
        self.assertIn("Bubblewrap unavailable", output)
        self.assertIn("apt-get update", output)
        setup_seconds, package_seconds, _ = self._bubblewrap_timings(output)
        self.assertGreaterEqual(package_seconds, 3,
                                f"apt failure must report elapsed package time, not 0:\n{output}")
        self.assertGreaterEqual(setup_seconds, package_seconds)
        # The same trap must cover a failure in the install phase: update
        # succeeds instantly, install sleeps 2s per attempt and fails.
        self.write("bin/apt-get", """#!/bin/sh
case " $* " in
  *" install "*) sleep 2; echo 'Failed to fetch fixture archive' >&2; exit 1 ;;
  *) exit 0 ;;
esac
""", executable=True)
        result = self._run_bubblewrap_step(fake_bwrap)
        output = result.stdout + result.stderr
        self.assertNotEqual(result.returncode, 0, output)
        self.assertIn("Bubblewrap unavailable", output)
        self.assertIn("apt-get install", output)
        _, package_seconds, _ = self._bubblewrap_timings(output)
        self.assertGreaterEqual(package_seconds, 3,
                                f"apt install failure must report elapsed package time, not 0:\n{output}")

    def test_bubblewrap_success_without_apt_keeps_package_seconds_zero(self):
        self.write("bin/sudo", "#!/bin/sh\nexec \"$@\"\n", executable=True)
        self.write("bin/apt-get",
                   "#!/bin/sh\necho 'apt must not run when the probe passes' >&2\nexit 9\n",
                   executable=True)
        fake_bwrap = self.write("fake-bwrap", """#!/bin/sh
case "$1" in
  --help) echo 'usage: fake bwrap --bind-fd' ;;
  --version) echo 'bubblewrap fixture' ;;
  *) exit 0 ;;
esac
exit 0
""", executable=True)
        result = self._run_bubblewrap_step(fake_bwrap)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 0, output)
        self.assertIn("package preparation unnecessary", output)
        _, package_seconds, _ = self._bubblewrap_timings(output)
        self.assertEqual(package_seconds, 0)

    def test_bubblewrap_retry_after_timed_out_install_recovers_interrupted_dpkg(self):
        # A timed-out apt-get install is retried. The killed attempt leaves dpkg
        # interrupted, and apt refuses every install until `dpkg --configure -a`
        # finishes the unpack; the retry must recover that state before running.
        # Runner failure in CI run 42762761224. [ORB-23887]
        state = self.root / "bubblewrap-state"
        state.mkdir()
        self.env["FIXTURE_BUBBLEWRAP_STATE"] = str(state)
        self.write("bin/sudo", "#!/bin/sh\nexec \"$@\"\n", executable=True)
        self.write("bin/apt-get", """#!/bin/sh
case " $* " in
  *" install "*)
    if [ -e "$FIXTURE_BUBBLEWRAP_STATE/dpkg-interrupted" ]; then
      echo 'E: dpkg was interrupted, you must manually run sudo dpkg --configure -a' >&2
      exit 100
    fi
    if [ ! -e "$FIXTURE_BUBBLEWRAP_STATE/install-attempted" ]; then
      : >"$FIXTURE_BUBBLEWRAP_STATE/install-attempted"
      : >"$FIXTURE_BUBBLEWRAP_STATE/dpkg-interrupted"
      exit 124
    fi
    : >"$FIXTURE_BUBBLEWRAP_STATE/bwrap-ready"
    exit 0 ;;
  *) exit 0 ;;
esac
""", executable=True)
        self.write("bin/dpkg", """#!/bin/sh
[ "$*" = '--configure -a' ] || exit 2
rm -f "$FIXTURE_BUBBLEWRAP_STATE/dpkg-interrupted"
exit 0
""", executable=True)
        fake_bwrap = self.write("fake-bwrap", """#!/bin/sh
case "$1" in
  --help) echo 'usage: fake bwrap --bind-fd' ;;
  --version) echo 'bubblewrap fixture' ;;
  *) [ -e "$FIXTURE_BUBBLEWRAP_STATE/bwrap-ready" ] || {
       echo 'setting up uid map: Permission denied' >&2; exit 1; } ;;
esac
exit 0
""", executable=True)
        result = self._run_bubblewrap_step(fake_bwrap)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 0, output)
        self.assertIn("Bubblewrap probe passed without an AppArmor profile", output)

    def test_slow_step_past_the_removed_cap_completes(self):
        # Sleep stands in for a correct step that loses the CPU under idle
        # scheduling. 25s is past the removed 10s and 20s caps.
        step = {"id": "slow-compiler-step", "run": f"sleep {self_test_hang.SLOW_FIXTURE_SECONDS}\n"}
        started = time.monotonic()
        outputs, _, _ = self.run_step(step)
        self.assertEqual(outputs, {})
        self.assertGreater(time.monotonic() - started, 20)

    def test_hung_step_fails_and_names_the_step(self):
        step = {"id": "hung-compiler-step", "run": "sleep 30\n"}
        with self.assertRaises(AssertionError) as caught:
            self.run_step(step, timeout=self_test_hang.HANG_PROBE_SECONDS)
        self.assertIn(
            "hung step: hung-compiler-step "
            f"(command bash exceeded {self_test_hang.HANG_PROBE_SECONDS:g}s)",
            str(caught.exception))

    def test_timeout_reaps_live_leader_and_exited_leader_descendant(self):
        # Public run() boundary used by the workflow fixtures. The leader must
        # not outlive the hang error, and neither may a child that inherited
        # the output pipes and stayed in the leader's process group.
        self._run_timeout_fixtures(_stop_owned_processes)

    def test_fallback_cleanup_never_signals_a_reused_pid(self):
        # The real timeout fixture records real pids; each cleanup call (the
        # addCleanup registration and the finally block) then runs against a
        # deterministic model that retires the owned incarnation and reuses
        # its number at each point after the ownership probe could have run.
        if not hasattr(os, "pidfd_open"):
            self.skipTest("pidfd reservation needs Linux 5.3")
        seen = []

        def stop_under_churn(record, marker):
            pids = _recorded_pids(record)
            self.assertTrue(pids, "the fixture must record its processes")
            for churn in ("none", "before-open", "after-open", "after-probe", "after-alive"):
                with self.subTest(churn=churn, pids=len(pids)):
                    model = _PidChurnModel(pids, marker, churn)
                    model.run(_stop_owned_processes, record)
                    self.assertEqual(model.unsafe, [], "a replacement must never be signalled")
                    self.assertEqual(model.open_fds, set(), "every reservation must be closed")
                    if churn == "none":
                        self.assertEqual(model.killed_originals, set(pids),
                                         "every still-owned process must be terminated")
                    else:
                        self.assertEqual(model.killed_originals & model.retired_originals, set())
            seen.append(len(pids))

        # Cleanups run last-registered first, so this check runs after both
        # fixtures' addCleanup registrations have fired.
        self.addCleanup(lambda: self.assertEqual(
            sorted(seen), [1, 1, 2, 2], "both registrations must run for both fixtures"))
        self._run_timeout_fixtures(stop_under_churn)

    def _run_timeout_fixtures(self, stop):
        if not Path("/proc/self/stat").exists():
            self.skipTest("process liveness is observed through /proc")
        limit = self_test_hang.HANG_PROBE_SECONDS
        exited = textwrap.dedent("""\
            import os, sys, time
            record = sys.argv[1]
            child = os.fork()
            if child == 0:
                time.sleep(30)
                os._exit(0)
            temporary = record + ".tmp"
            with open(temporary, "w", encoding="utf-8") as handle:
                handle.write(f"{os.getpid()}\\n{child}\\n")
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(temporary, record)
            os._exit(0)
            """)
        live = textwrap.dedent("""\
            import os, sys, time
            record = sys.argv[1]
            temporary = record + ".tmp"
            with open(temporary, "w", encoding="utf-8") as handle:
                handle.write(f"{os.getpid()}\\n")
                handle.flush()
                os.fsync(handle.fileno())
            os.replace(temporary, record)
            time.sleep(30)
            """)
        for step, script, count in (
                ("live-leader", live, 1),
                ("exited-leader-with-descendant", exited, 2)):
            with self.subTest(step=step):
                record = self.root / f"{step}.pids"
                marker = str(record)
                self.addCleanup(stop, record, marker)
                try:
                    with self.assertRaises(AssertionError) as caught:
                        self_test_hang.run(
                            [sys.executable, "-c", script, marker],
                            step=step, cwd=self.root, capture_output=True, text=True,
                            timeout=limit, ready_file=record)
                    self.assertIn(
                        f"hung step: {step} (command {sys.executable} exceeded {limit:g}s)",
                        str(caught.exception))
                    pids = _recorded_pids(record)
                    self.assertEqual(len(pids), count, "the fixture must record every process")
                    running = [f"{pid}:{_owned_state(pid, marker)}" for pid in pids
                               if _owned_state(pid, marker) in {"R", "S", "D", "T"}]
                    self.assertEqual(running, [], "run() must terminate fixture processes before returning")
                finally:
                    stop(record, marker)

    def test_ready_file_timeout_preserves_group_identity(self):
        assert_hang_group_identity(self, lambda: self_test_hang.run(
            ["fixture"], step="identity fixture", ready_file="empty-ready-file",
            capture_output=True, timeout=1))

    def test_run_delivers_input_without_an_explicit_stdin_pipe(self):
        # communicate() drops input when the child stdin is not a pipe, and the
        # child then inherits the parent's stdin. Callers that already pass
        # stdin=PIPE keep working.
        payload = "fixture-stdin-bytes\n"
        child = "import sys; sys.stdout.write(sys.stdin.read())"
        cases = ({}, {"stdin": subprocess.PIPE})
        for extra in cases:
            with self.subTest(**extra):
                result = self_test_hang.run(
                    [sys.executable, "-c", child],
                    step="hang input delivery",
                    input=payload,
                    capture_output=True,
                    text=True,
                    timeout=30,
                    **extra,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout, payload)


class _PidChurnModel:
    """Deterministic /proc and pidfd view of recorded pids that exit and are reused.

    Every recorded pid starts as one live, marked fixture incarnation. At the
    chosen point the helper's own primitives run, that incarnation retires and
    an unmarked replacement takes the same number. A pidfd pins the incarnation
    current when it was opened; signalling it affects only that incarnation,
    while a numeric `os.kill` is recorded as unsafe.
    """

    POINTS = {"before-open": "open", "after-open": "opened", "after-probe": "probed",
              "after-alive": "alive"}

    def __init__(self, pids, marker, churn):
        self.marker = marker
        self.churn = churn
        self.pids = list(pids)
        self.generation = {pid: 0 for pid in self.pids}
        self.fds = {}
        self.open_fds = set()
        self.next_fd = 1000
        self.killed_originals = set()
        self.retired_originals = set()
        self.unsafe = []
        self.fired = set()

    def _churn_at(self, point, pid):
        if self.POINTS.get(self.churn) == point and pid not in self.fired:
            self.fired.add(pid)
            self.retired_originals.add(pid)
            self.generation[pid] += 1

    def read_proc(self, pid):
        if self.generation[pid] == 0:
            result = (f"python -c script {self.marker}".encode(), "1 (python) S 0 0")
        else:
            result = (b"unrelated replacement", "1 (sleep) S 0 0")
        self._churn_at("probed", pid)
        return result

    def pidfd_open(self, pid):
        self._churn_at("open", pid)
        fd = self.next_fd
        self.next_fd += 1
        self.fds[fd] = (pid, self.generation[pid])
        self.open_fds.add(fd)
        self._churn_at("opened", pid)
        return fd

    def pidfd_is_alive(self, fd):
        pid, generation = self.fds[fd]
        alive = self.generation[pid] == generation
        self._churn_at("alive", pid)
        return alive

    def pidfd_signal(self, fd, number):
        pid, generation = self.fds[fd]
        if self.generation[pid] != generation:
            raise ProcessLookupError(pid)
        if generation == 0:
            self.killed_originals.add(pid)
        else:
            self.unsafe.append(("pidfd", pid))

    def pidfd_close(self, fd):
        self.open_fds.discard(fd)

    def numeric_kill(self, pid, number):
        self.unsafe.append(("kill", pid))

    def run(self, stop, record):
        patched = {"_read_proc_identity": self.read_proc, "_pidfd_open": self.pidfd_open,
                   "_pidfd_is_alive": self.pidfd_is_alive, "_pidfd_signal": self.pidfd_signal,
                   "_pidfd_close": self.pidfd_close}
        with mock.patch.dict(globals(), patched), mock.patch.object(os, "kill", self.numeric_kill):
            stop(record, self.marker)


def _recorded_pids(path):
    if not path.exists():
        return []
    return [int(line) for line in path.read_text().split() if line.strip()]


def _read_proc_identity(pid):
    """Return `(cmdline, stat)` for whichever process currently holds `pid`."""
    return (Path(f"/proc/{pid}/cmdline").read_bytes().replace(b"\x00", b" "),
            Path(f"/proc/{pid}/stat").read_text())


def _owned_state(pid, marker):
    """Return the /proc state when pid is still this fixture, else None.

    This observes only. It never authorizes a signal: the number can name a
    different process by the time anyone acts on it (see `_pin_owned_process`).
    """
    try:
        command, stat = _read_proc_identity(pid)
    except (FileNotFoundError, ProcessLookupError):
        # A process that exits between open and read fails with ESRCH.
        return None
    if marker.encode() not in command:
        return None
    return stat.rsplit(")", 1)[1].split(None, 1)[0]


def _pidfd_open(pid):
    return os.pidfd_open(pid)


def _pidfd_is_alive(fd):
    """A pidfd becomes readable once the incarnation it pins has exited."""
    readable, _, _ = select.select([fd], [], [], 0)
    return not readable


def _pidfd_signal(fd, number):
    signal.pidfd_send_signal(fd, number)


def _pidfd_close(fd):
    os.close(fd)


def _pin_owned_process(pid, marker):
    """Reserve `pid` as a pidfd only when it is verifiably this fixture.

    The pidfd is opened first and pins one incarnation. The ownership probe
    then runs and the pidfd must still be alive afterwards: a number that was
    retired and reused before the probe read it leaves the pidfd readable, so
    the replacement is never mistaken for the fixture. Returns None when the
    process is gone or not ours.
    """
    try:
        fd = _pidfd_open(pid)
    except ProcessLookupError:
        return None
    try:
        if _owned_state(pid, marker) is None or not _pidfd_is_alive(fd):
            _pidfd_close(fd)
            return None
    except BaseException:
        _pidfd_close(fd)
        raise
    return fd


def _stop_owned_processes(path, marker):
    """SIGKILL every recorded process that is still a reserved fixture incarnation.

    Reserve every recorded identity before signalling any, and signal only
    through the pidfds: a saved numeric PID is never signalled, so an exit and
    PID reuse after the ownership probe cannot redirect the kill.
    """
    pinned = []
    try:
        for pid in _recorded_pids(path):
            fd = _pin_owned_process(pid, marker)
            if fd is not None:
                pinned.append(fd)
        for fd in pinned:
            try:
                _pidfd_signal(fd, signal.SIGKILL)
            except ProcessLookupError:
                pass
    finally:
        for fd in pinned:
            _pidfd_close(fd)


@unittest.skipIf(yaml is None, "PyYAML not installed; the workflow guard skips locally without it")
class NextestShardWorkflowTests(unittest.TestCase):
    """Run the shard steps with stub tools: the shard jobs and the Check job's wait agree."""

    def setUp(self):
        temporary = tempfile.TemporaryDirectory(dir=SCRATCH_ROOT, prefix="nextest-shards-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.document = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())
        self.calls = self.root / "calls"
        self.tmpdir_records = self.root / "tmpdir-records"
        # Each stub records its argv, one JSON list per line. It names the real
        # interpreter: the python3 stub shadows it on PATH.
        record = (
            f"#!{sys.executable}\nimport json, os, sys\n"
            f"open({str(self.calls)!r}, 'a').write(json.dumps(sys.argv[1:]) + '\\n')\n"
            "tmpdir = os.environ.get('TMPDIR')\n"
            f"open({str(self.tmpdir_records)!r}, 'a').write(json.dumps({{'tmpdir': tmpdir, 'exists': bool(tmpdir and os.path.isdir(tmpdir))}}) + '\\n')\n"
            "raise SystemExit(int(os.environ.get('SHARD_FIXTURE_EXIT', '0')))\n"
        )
        for path in (self.root / "bin/python3", self.root / "scripts/build/cpu-utilisation.sh"):
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(record)
            path.chmod(0o755)

    @unittest.skipUnless(hasattr(os, "mkfifo") and shutil.which("flock"), "requires Unix FIFOs and flock")
    def test_proof_start_waits_for_lock_and_wait_propagates_result(self):
        job = self.document["jobs"]["test-build"]
        steps = {step.get("name"): step for step in job["steps"]}
        names = list(steps)
        start_name, wait_name = "Start the shard coverage proof", "Prove the shards cover every test"
        for name in [f"Upload nextest archive part {n}/4" for n in range(1, 5)] + ["Upload test build timings"]:
            self.assertLess(names.index(start_name), names.index(name))
            self.assertLess(names.index(name), names.index(wait_name))

        for outcome in ("0", "7", "interrupted"):
            with self.subTest(outcome=outcome):
                root = self.root / outcome
                (root / "bin").mkdir(parents=True)
                (root / "scripts/ci").mkdir(parents=True)
                os.mkfifo(root / "admit")
                os.mkfifo(root / "finish")
                flock = root / "bin/flock"
                flock.write_text('#!/bin/bash\nif [[ "$1" == 9 ]]; then\n'
                                 '  touch "$RUNNER_TEMP/lock-paused"\n'
                                 '  read -r _ < "$RUNNER_TEMP/admit"\nfi\n'
                                 f'exec {shlex.quote(shutil.which("flock"))} "$@"\n')
                flock.chmod(0o755)
                proof = root / "scripts/ci/ci-guardrails.sh"
                proof.write_text('#!/bin/bash\ntouch "$RUNNER_TEMP/proof-running"\n'
                                 'read -r _ < "$RUNNER_TEMP/finish"\n'
                                 'echo "proof diagnostic"\n'
                                 + ('kill -KILL "$PPID"\n' if outcome == "interrupted" else f'exit {outcome}\n'))
                proof.chmod(0o755)
                env = dict(os.environ, RUNNER_TEMP=str(root), PATH=f"{root / 'bin'}:{os.environ['PATH']}")

                def await_file(path):
                    deadline = time.monotonic() + 10
                    while not path.exists() and time.monotonic() < deadline:
                        time.sleep(0.01)
                    self.assertTrue(path.exists(), f"timed out waiting for {path}")

                # The step leader is reaped by wait/communicate before cleanup.
                # process_group=0 makes it a group leader in this session, so an
                # unreaped anchor can join that group. A new session cannot be
                # joined (EPERM). killpg runs only while the anchor still holds
                # the group, so a reaped leader's PGID is never signalled after
                # the group has been released.
                blocked_on_stdin = [sys.executable, "-c", "import sys; sys.stdin.buffer.read()"]

                def reserve_group(leader):
                    try:
                        anchor = subprocess.Popen(
                            blocked_on_stdin,
                            stdin=subprocess.PIPE,
                            stdout=subprocess.DEVNULL,
                            stderr=subprocess.DEVNULL,
                            process_group=leader.pid,
                        )
                    except Exception:
                        if leader.returncode is None:
                            try:
                                os.killpg(leader.pid, signal.SIGKILL)
                            except ProcessLookupError:
                                pass
                            leader.wait(timeout=1)
                        raise
                    self.addCleanup(stop_process_group, leader, anchor)
                    return anchor

                def stop_process_group(process, anchor):
                    if anchor.returncode is None:
                        try:
                            os.killpg(process.pid, signal.SIGKILL)
                        except ProcessLookupError:
                            pass
                    for owned in (process, anchor):
                        if owned.returncode is not None:
                            continue
                        try:
                            owned.wait(timeout=1)
                        except subprocess.TimeoutExpired as error:
                            raise AssertionError("workflow step process did not stop") from error
                    if anchor.stdin is not None:
                        anchor.stdin.close()

                start = subprocess.Popen(["bash", "-e", "-c", steps[start_name]["run"]],
                                         cwd=root, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                         process_group=0)
                reserve_group(start)
                await_file(root / "lock-paused")
                try:
                    start.wait(timeout=0.5)
                    released_early = True
                except subprocess.TimeoutExpired:
                    released_early = False
                with (root / "admit").open("w") as pipe:
                    pipe.write("go\n")
                self.assertEqual(start.wait(timeout=10), 0)
                await_file(root / "proof-running")
                wait = subprocess.Popen(["bash", "-e", "-c", steps[wait_name]["run"]],
                                        cwd=root, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                                        process_group=0)
                reserve_group(wait)
                try:
                    self.assertIsNone(wait.poll(), "wait returned while proof was still running")
                finally:
                    with (root / "finish").open("w") as pipe:
                        pipe.write("go\n")
                stdout, stderr = wait.communicate(timeout=10)
                self.assertEqual(wait.returncode, 1 if outcome == "interrupted" else int(outcome), stdout + stderr)
                self.assertIn("proof diagnostic", stdout)
                if outcome == "interrupted":
                    self.assertIn("without an exit status", stderr)
                self.assertFalse(released_early, "start released uploads before the proof acquired its lock")

    @staticmethod
    def resolve_gathered_directory(expression, step_results):
        """Evaluate a gather step's `${{ a.outcome == 'success' && a.outputs.download-path || ... || '' }}`.

        `step_results` maps a step id to `(outcome, download-path)`. A term counts only when
        every `outcome == 'success'` condition holds and its output is nonempty; the first
        such term wins, and a step the fixture does not list has not run.
        """
        assert expression.startswith("${{") and expression.endswith("}}"), expression
        for term in (term.strip() for term in expression[3:-2].split("||")):
            if term == "''":
                return ""
            *conditions, output = (operand.strip() for operand in term.split("&&"))
            holds = True
            for condition in conditions:
                match = re.fullmatch(r"steps\.([\w-]+)\.outcome == '(\w+)'", condition)
                assert match, f"unsupported condition {condition!r}"
                holds = holds and step_results.get(match.group(1), ("skipped", ""))[0] == match.group(2)
            match = re.fullmatch(r"steps\.([\w-]+)\.outputs\.download-path", output)
            assert match, f"unsupported operand {output!r}"
            path = step_results.get(match.group(1), ("skipped", ""))[1]
            if holds and path:
                return path
        return ""

    def run_step(self, job, name, expected_status=0, *, step_results=None):
        step = next(step for step in job["steps"] if step.get("name") == name)
        self.calls.write_text("")
        self.tmpdir_records.write_text("")
        env = dict(PATH=f"{self.root / 'bin'}:{os.environ['PATH']}", RUNNER_TEMP=str(self.root),
                   SHARD_FIXTURE_EXIT=str(expected_status),
                   **self.document["env"], **job.get("env", {}))
        env.update({key: self.resolve_gathered_directory(value, step_results or {})
                    if "outputs.download-path" in str(value) else value
                    for key, value in step.get("env", {}).items()})
        cwd = self.root / step.get("working-directory", ".")
        cwd.mkdir(parents=True, exist_ok=True)
        if step.get("working-directory"):
            # Stub only the producer boundary, leaving the actual hardened
            # workflow shell and argument construction in execution.
            import subprocess
            helper = cwd / "scripts/ci-await-jobs.py"
            helper.parent.mkdir(parents=True, exist_ok=True)
            helper.write_text(f"import json, sys\nopen({str(self.calls)!r}, 'a').write(json.dumps(sys.argv) + '\\n')\n")
            subprocess.run(["git", "init"], cwd=cwd, capture_output=True, check=True)
            subprocess.run(["git", "config", "user.email", "fixture@example.invalid"],
                           cwd=cwd, capture_output=True, check=True)
            subprocess.run(["git", "config", "user.name", "Fixture"],
                           cwd=cwd, capture_output=True, check=True)
            subprocess.run(["git", "add", "scripts/ci-await-jobs.py"],
                           cwd=cwd, capture_output=True, check=True)
            subprocess.run(["git", "commit", "-m", "trusted producer"],
                           cwd=cwd, capture_output=True, check=True)
            env["ORBIT_DEPENDENCY_PRODUCER_SHA"] = subprocess.run(
                ["git", "rev-parse", "HEAD"], cwd=cwd,
                capture_output=True, text=True, check=True).stdout.strip()
        script = self.root / "step-script"
        script.write_text(step["run"])
        explicit_shell = step.get("shell")
        if explicit_shell is None:
            shell = "bash -e {0}"
        elif explicit_shell == "bash":
            shell = "bash --noprofile --norc -e -o pipefail {0}"
        else:
            shell = explicit_shell
        result = self_test_hang.run(
            [word.replace("{0}", str(script)) for word in shlex.split(shell)],
            step=name, cwd=cwd,
            env={key: str(value) for key, value in env.items()},
            text=True, capture_output=True)
        self.assertEqual(result.returncode, expected_status, result.stdout + result.stderr)
        return [json.loads(line) for line in self.calls.read_text().splitlines()]

    ARCHIVE_PARTS = 4
    ATTEMPT_1_ID = "nextest-archive-download"
    ATTEMPT_1_NAME = "Download nextest archive part 1-4"

    RETRY_ID = "nextest-archive-retry"
    RETRY_NAME = "Download nextest archive part 1-4 attempt 2"
    RETRY_IF = f"${{{{ steps.{ATTEMPT_1_ID}.outcome == 'failure' }}}}"
    GATHER_NAME = "Gather verified nextest archive parts"

    def run_extract_steps(self, job, expected_status=0):
        """Run Start + Finish nextest archive extraction and return recorded stub calls."""
        extract_dir = self.root / "archive-extract"
        if extract_dir.exists():
            shutil.rmtree(extract_dir)
        self.calls.write_text("")
        steps = {step.get("name"): step for step in job["steps"]}
        env = dict(os.environ, PATH=f"{self.root / 'bin'}:{os.environ['PATH']}",
                   RUNNER_TEMP=str(self.root), SHARD_FIXTURE_EXIT=str(expected_status),
                   **self.document["env"], **job.get("env", {}))
        env = {key: str(value) for key, value in env.items()}
        started = subprocess.run(
            ["bash", "-e", "-c", steps["Start nextest archive extraction"]["run"]],
            cwd=self.root, env=env, text=True, capture_output=True, timeout=10)
        self.assertEqual(started.returncode, 0, started.stdout + started.stderr)
        finished = subprocess.run(
            ["bash", "-e", "-c", steps["Finish nextest archive extraction"]["run"]],
            cwd=self.root, env=env, text=True, capture_output=True, timeout=10)
        self.assertEqual(finished.returncode, expected_status, finished.stdout + finished.stderr)
        return [json.loads(line) for line in self.calls.read_text().splitlines()]

    def retry_calls(self, step):
        """Run the retry step with a stub interpreter; return its helper calls and download-path."""
        output = self.root / "retry-output"
        output.write_text("")
        calls = self.run_step({"steps": [dict(step, env={"GITHUB_OUTPUT": str(output)})]}, step["name"])
        return calls, output.read_text()

    def check_archive_download(self, job):
        """Assert the parallel download plus its resuming retry; the variants test feeds it mutations."""
        steps = job["steps"]
        names = [step.get("name") for step in steps]
        uploaded = [step["with"]["name"] for other in self.document["jobs"].values() for step in other["steps"]
                    if step.get("uses", "").startswith("actions/upload-artifact@")
                    and str(step["with"]["name"]).startswith("nextest-archive-")]
        self.assertEqual(len(uploaded), self.ARCHIVE_PARTS)
        self.assertEqual([name for name in names if str(name).startswith("Download nextest archive")],
                         [self.ATTEMPT_1_NAME, self.RETRY_NAME])
        attempt1, retry = (steps[names.index(name)] for name in (self.ATTEMPT_1_NAME, self.RETRY_NAME))
        self.assertEqual(attempt1.get("id"), self.ATTEMPT_1_ID)
        self.assertTrue(attempt1["uses"].startswith("actions/download-artifact@"))
        self.assertEqual(
            set(attempt1["with"]), {"pattern", "merge-multiple", "digest-mismatch", "path"},
            "attempt 1 uses run-scoped pattern only: no run-id, token or artifact ids")
        self.assertEqual(attempt1["with"]["pattern"], "nextest-archive-*")
        self.assertIs(attempt1["with"]["merge-multiple"], True)
        self.assertEqual(attempt1["with"]["digest-mismatch"], "error")
        self.assertTrue(attempt1["with"]["path"].startswith("${{ runner.temp }}/"))
        self.assertEqual(
            attempt1.get("timeout-minutes"), 2,
            "the action cannot see a stall, so its step limit bounds one; the slowest of 285 "
            "measured healthy downloads took 50.7 s")
        self.assertNotIn("if", attempt1, "the first attempt always runs")
        self.assertIs(attempt1.get("continue-on-error"), True)

        self.assertEqual(retry.get("id"), self.RETRY_ID)
        self.assertEqual(retry.get("if"), self.RETRY_IF, "the retry runs only when attempt 1 failed")
        self.assertNotIn("continue-on-error", retry,
                         "a part still missing after the retry must fail the job before extraction")
        self.assertEqual(retry["env"], {"GITHUB_TOKEN": "${{ secrets.GITHUB_TOKEN }}"},
                         "the helper takes the run from the runner's own environment")
        self.assertEqual(job["permissions"], {"contents": "read", "actions": "read"},
                         "listing this run's artifacts needs actions: read, and nothing needs more")
        calls, output = self.retry_calls(retry)
        directory = str(self.root / "nextest-archive-parts/all-attempt-2")
        self.assertNotEqual(directory, attempt1["with"]["path"].replace("${{ runner.temp }}", str(self.root)),
                            "a failed attempt's bytes are never reused")
        self.assertEqual(output, f"download-path={directory}\n")
        self.assertEqual([call[1] for call in calls], uploaded, "the retry covers every uploaded part")
        budgets = []
        for part, call in enumerate(calls, 1):
            self.assertTrue(call[0].endswith("/ci-download-artifact.py"))
            self.assertEqual(call[2:5], [f"nextest-transfer.tar.zst.{part}", directory, "--budget-seconds"])
            self.assertEqual(call[6], "--stall-seconds")
            self.assertLessEqual(float(call[7]), 60, "a silent connection is dropped within a minute")
            budgets.append(float(call[5]))
            self.assertGreaterEqual(
                budgets[-1], 240,
                "a slow part that keeps moving needs four minutes to pass at about 0.9 MB/s")
        self.assertLess(sum(budgets), retry["timeout-minutes"] * 60,
                        "the budgets must end the retry before its step limit does")
        self.assertLess(
            attempt1["timeout-minutes"] + retry["timeout-minutes"], job["timeout-minutes"],
            "the download attempts must fit the shard's job timeout")
        # Extraction reads only the gathered directory, filled from verified attempts,
        # and overlaps toolchain join, tool installs and Bubblewrap probe before nextest.
        gather_name = self.GATHER_NAME
        start_extract = "Start nextest archive extraction"
        finish_extract = "Finish nextest archive extraction"
        self.assertEqual(names.count(gather_name), 1)
        gather = steps[names.index(gather_name)]
        self.assertLess(names.index(self.RETRY_NAME), names.index(gather_name))
        self.assertLess(names.index(gather_name), names.index(start_extract))
        self.assertLess(names.index(start_extract), names.index("Finish the pinned toolchain install"))
        self.assertLess(names.index("Prepare and probe Bubblewrap for the Linux boundary tests"),
                        names.index(finish_extract))
        self.assertLess(names.index(finish_extract), names.index("Run nextest shard"))
        self.assertEqual(set(gather["env"]), {"NEXTEST_PARTS_DIR"})
        terms = [term.strip() for term in gather["env"]["NEXTEST_PARTS_DIR"][3:-2].split("||")]
        self.assertEqual(terms, [
            *(f"steps.{step}.outcome == 'success' && steps.{step}.outputs.download-path"
              for step in (self.RETRY_ID, self.ATTEMPT_1_ID)), "''"],
            "parts come only from an attempt that verified all of them")
        for name in (gather_name, start_extract, finish_extract, "Run nextest shard"):
            step = steps[names.index(name)]
            self.assertIsNone(re.search(r"always\(\)|failure\(\)|cancelled\(\)", str(step.get("if", ""))),
                              f"{name} must not run after a failed gather or download")
        self.assertIn('"$RUNNER_TEMP/nextest-archive/nextest-transfer.tar.zst"',
                      steps[names.index(start_extract)]["run"])

    def gather_results(self, **outcomes):
        """Step results for a gather run, with every part present in each listed attempt's directory."""
        results = {}
        for name, outcome in outcomes.items():
            directory = self.root / f"download-{name}"
            directory.mkdir()
            for part in range(1, self.ARCHIVE_PARTS + 1):
                (directory / f"nextest-transfer.tar.zst.{part}").write_text(f"part {part} {name} {outcome}")
            results[{"first": self.ATTEMPT_1_ID, "retry": self.RETRY_ID}[name]] = (outcome, str(directory))
        return results

    def test_every_test_job_downloads_the_parts_and_resumes_a_failed_download(self):
        jobs = {name: job for name, job in self.document["jobs"].items()
                if name.startswith("test-") and name != "test-build"}
        self.assertEqual(len(jobs), int(self.document["env"]["NEXTEST_PARTITIONS"]))
        for job_id, job in jobs.items():
            with self.subTest(job=job_id):
                self.check_archive_download(job)

    def test_gather_collects_the_parts_from_the_attempt_that_verified_them(self):
        job = self.document["jobs"]["test-1"]
        gathered = self.root / "nextest-archive"
        for outcomes, source in (({"first": "success"}, "first"),
                                 ({"first": "failure", "retry": "success"}, "retry")):
            with self.subTest(source=source):
                self.run_step(job, self.GATHER_NAME, step_results=self.gather_results(**outcomes))
                self.assertEqual({path.name: path.read_text() for path in gathered.iterdir()},
                                 {f"nextest-transfer.tar.zst.{p}": f"part {p} {source} success"
                                  for p in range(1, self.ARCHIVE_PARTS + 1)})
                [extract] = self.run_extract_steps(job)
                self.assertEqual(extract[2:], [str(gathered / "nextest-transfer.tar.zst"), str(self.root),
                                               "--parts", str(self.ARCHIVE_PARTS)])
                shutil.rmtree(gathered)
                for directory in self.root.glob("download-*"):
                    shutil.rmtree(directory)

    def test_gather_refuses_parts_no_attempt_verified(self):
        job = self.document["jobs"]["test-1"]
        self.run_step(job, self.GATHER_NAME, expected_status=1,
                      step_results=self.gather_results(first="failure", retry="failure"))
        self.assertEqual(list((self.root / "nextest-archive").iterdir()), [])

    def test_the_archive_check_rejects_an_unbounded_unverified_or_foreign_download(self):
        job = self.document["jobs"]["test-1"]
        self.check_archive_download(job)

        def mutate(change):
            variant = copy.deepcopy(job)
            change({step.get("name"): step for step in variant["steps"]}, variant)
            return variant

        def edit_retry(old, new):
            def change(steps, _job):
                self.assertIn(old, steps[self.RETRY_NAME]["run"])
                steps[self.RETRY_NAME]["run"] = steps[self.RETRY_NAME]["run"].replace(old, new)
            return change

        def no_digest(steps, _job):
            del steps[self.ATTEMPT_1_NAME]["with"]["digest-mismatch"]

        def other_run(steps, _job):
            steps[self.ATTEMPT_1_NAME]["with"]["run-id"] = "${{ github.run_id }}"

        def retry_continues(steps, _job):
            steps[self.RETRY_NAME]["continue-on-error"] = True

        def retry_always(steps, _job):
            del steps[self.RETRY_NAME]["if"]

        def retry_renamed(steps, _job):
            steps[self.RETRY_NAME]["name"] = "Retry nextest archive parts"

        def short_step(steps, _job):
            steps[self.RETRY_NAME]["timeout-minutes"] = 16

        def forever(steps, _job):
            steps[self.RETRY_NAME]["timeout-minutes"] = 45

        def write_access(_steps, variant):
            variant["permissions"]["actions"] = "write"

        def gather_ignores_outcome(steps, _job):
            gather = steps[self.GATHER_NAME]
            gather["env"] = {key: value.replace(f"steps.{self.RETRY_ID}.outcome == 'success' && ", "")
                             for key, value in gather["env"].items()}

        def extraction_after_failure(steps, _job):
            steps["Start nextest archive extraction"]["if"] = "${{ always() }}"

        changes = {change.__name__: change for change in (
            no_digest, other_run, retry_continues, retry_always, retry_renamed, short_step, forever,
            write_access, gather_ignores_outcome, extraction_after_failure)}
        changes["long_stall"] = edit_retry("--stall-seconds 30", "--stall-seconds 240")
        changes["unknown_artifact"] = edit_retry("nextest-archive-$part", "nextest-other-$part")
        changes["shared_directory"] = edit_retry("all-attempt-2", "all-attempt-1")
        for name, change in changes.items():
            with self.subTest(variant=name):
                with self.assertRaises(AssertionError):
                    self.check_archive_download(mutate(change))

    def test_shard_jobs_partition_once_each_and_the_check_job_awaits_all_of_them(self):
        shards = int(self.document["env"]["NEXTEST_SHARDS"])
        partition_count = int(self.document["env"]["NEXTEST_PARTITIONS"])
        jobs = self.document["jobs"]
        shard_jobs = {job_id: job for job_id, job in jobs.items() if job_id.startswith("test-")
                      and job_id != "test-build"}
        self.assertGreater(shards, 1)
        # The test jobs `needs:` the whole build job; the partition guard
        # follows the last upload, so it proves the archive the shards download.
        parts = int(self.document["env"]["NEXTEST_ARCHIVE_PARTS"])
        self.assertGreater(parts, 1)
        build_steps = [step.get("name") for step in jobs["test-build"]["steps"]]
        uploads = [f"Upload nextest archive part {k}/{parts}" for k in range(1, parts + 1)]
        self.assertEqual([name for name in build_steps if name and name.startswith("Upload nextest archive")],
                         uploads)
        upload = uploads[-1]
        self.assertLess(build_steps.index(upload), build_steps.index("Prove the shards cover every test"))
        [pack] = self.run_step(jobs["test-build"], "Pack nextest archive for transfer")
        self.assertEqual(pack[1], "pack")
        self.assertEqual(pack[4:], ["--parts", str(parts)])
        for k, name in enumerate(uploads, 1):
            upload_step = next(step for step in jobs["test-build"]["steps"] if step.get("name") == name)
            self.assertEqual(upload_step["with"]["path"].replace("${{ runner.temp }}", str(self.root)),
                             f"{pack[3]}.{k}")
        partitions = {}
        for job_id, job in shard_jobs.items():
            with self.subTest(job=job_id):
                self.assertNotIn("strategy", job, "Orbit's rerun certification needs literal shard jobs")
                self.assertEqual(job["steps"], shard_jobs["test-1"]["steps"], "every shard runs the same steps")
                [nextest] = self.run_step(job, "Run nextest shard")
                self.check_nextest_tmpdir_record()
                [extract] = self.run_extract_steps(job)
                self.assertEqual(extract[:2], [pack[0], "extract"])
                self.assertEqual(extract[2:], [str(self.root / "nextest-archive" / Path(pack[3]).name),
                                               str(self.root), "--parts", str(parts)])
                self.assertEqual(parts, self.ARCHIVE_PARTS)
                self.check_archive_download(job)
                # Orbit's emission proof admits one sibling need only behind
                # the same full scope gate, with the sibling needing exactly
                # the gate jobs; the deployed engine refuses any other shape.
                self.assertEqual(job["needs"], ["pr-state", "scope", "test-build"])
                self.assertEqual(job["if"], jobs["test-build"]["if"])
                self.assertIn("!cancelled()", job["if"],
                              "a failed build must fail the shard, not skip a required check")
                step_names = [step.get("name") for step in job["steps"]]
                self.assertEqual(step_names[0], "Require a successful test build")
                self.assertNotIn("Await the nextest archive", step_names, "shards no longer poll for the archive")
                # Orbit folds the shard's failure onto the build by the
                # waiter's `ci-await: <job> concluded <conclusion>:` line.
                require = job["steps"][0]
                self.assertEqual(require["env"], {"TEST_BUILD_RESULT": "${{ needs.test-build.result }}"})
                for result, status, stderr in (
                        ("success", 0, ""),
                        ("failure", 1, f"ci-await: {jobs['test-build']['name']} concluded failure: "
                                       "https://github.com/fixture/repository/actions/runs/7\n"),
                        ("cancelled", 1, f"ci-await: {jobs['test-build']['name']} concluded cancelled: "
                                         "https://github.com/fixture/repository/actions/runs/7\n")):
                    completed = self_test_hang.run(
                        ["bash", "-e", "-c", require["run"]],
                        step=require["name"], cwd=self.root, text=True, capture_output=True,
                        env={"PATH": os.environ["PATH"], "TEST_BUILD_RESULT": result,
                             "GITHUB_SERVER_URL": "https://github.com",
                             "GITHUB_REPOSITORY": "fixture/repository", "GITHUB_RUN_ID": "7"})
                    self.assertEqual((completed.returncode, completed.stdout, completed.stderr),
                                     (status, "", stderr))
                self.assertLess(step_names.index("Gather verified nextest archive parts"),
                                step_names.index("Start nextest archive extraction"))
                self.assertLess(step_names.index("Finish nextest archive extraction"),
                                step_names.index("Run nextest shard"))
                # nextest runs the tests the extraction wrote, from its metadata.
                self.assertNotIn("--archive-file", nextest)
                self.assertEqual(nextest[nextest.index("--binaries-metadata") + 1],
                                 "target/nextest/binaries-metadata.json")
                self.assertEqual(nextest[nextest.index("--cargo-metadata") + 1],
                                 "target/nextest/cargo-metadata.json")
                self.assertEqual(nextest[nextest.index("--target-dir-remap") + 1], f"{extract[3]}/target")
                self.assertEqual(nextest[nextest.index("--workspace-remap") + 1], extract[3])
                self.assertEqual(nextest[:4], ["--label", "nextest", "--", "cargo"])
                self.assertIn("--no-fail-fast", nextest)
                self.assertNotIn("--run-ignored", nextest)
                partition = nextest[nextest.index("--partition") + 1]
                self.assertNotIn(partition, partitions, f"{job_id} repeats {partitions.get(partition)}'s shard")
                partitions[partition] = job["name"]
        self.assertEqual(sorted(partitions),
                         sorted(f"count:{k}/{partition_count}" for k in range(1, partition_count + 1)),
                         "the test runners must select every count partition "
                         "of NEXTEST_PARTITIONS")
        # The literal shard names are the agent-main ruleset's; the additional
        # partition jobs run the shard steps under names outside it.
        self.assertEqual(sorted(partitions.values()),
                         sorted([f"Test shard {k}/{shards}" for k in range(1, shards + 1)]
                                + [jobs["test-extra"]["name"], jobs["test-partition-2"]["name"],
                                   jobs["test-partition-6"]["name"], jobs["test-partition-7"]["name"],
                                   jobs["test-partition-8"]["name"], *[jobs[f"test-partition-{k}"]["name"] for k in range(9, 14)]]))
        [wait] = self.run_step(jobs["ci"], "Await the test build and nextest shards")
        self.assertEqual(wait[0], "scripts/ci-await-jobs.py")
        self.assertEqual(wait[1], "--timeout-seconds")
        awaited = wait[4::2]
        self.assertEqual(wait[3::2], ["--job"] * len(awaited))
        required = {*partitions.values(), jobs["test-build"]["name"], jobs["apple-target"]["name"],
                    *[job["name"] for name, job in jobs.items() if name.startswith("guardrails")]}
        self.assertEqual(sorted(awaited), sorted(required),
                         "the Check job's elapsed time must cover the test build, every shard, "
                         "the guardrails and the Apple target check")

    def test_check_and_apple_jobs_run_every_check_for_split_and_older_heads(self):
        # The jobs run the candidate's script under the workflow revision, so
        # a head cut before the split must still get the Apple type-check.
        jobs = self.document["jobs"]
        steps = ((jobs["ci"], "Run format, Clippy, documentation and supply-chain checks"),
                 (jobs["apple-target"], "Run the Apple-target type-check"))
        record = ("#!/usr/bin/env python3\nimport json, sys\n"
                  f"open({str(self.calls)!r}, 'a').write(json.dumps(sys.argv) + '\\n')\n")
        rustup = self.root / "bin/rustup"
        rustup.write_text(record)
        rustup.chmod(0o755)
        for path, modes, expected in (
                ("scripts/ci/ci-guardrails.sh", "--checks --checks-core --checks-apple",
                 [[["--checks-core"]], [["--checks-apple"]]]),
                ("scripts/ci/ci-guardrails.sh", "--checks",
                 [[["target", "add", "aarch64-apple-darwin"], ["--checks"]], []]),
                ("scripts/ci-guardrails.sh", "--checks",
                 [[["target", "add", "aarch64-apple-darwin"], ["--checks"]], []])):
            with self.subTest(path=path, modes=modes):
                script = self.root / path
                script.parent.mkdir(parents=True, exist_ok=True)
                script.write_text(record + f"# {modes}\n" + "sys.exit(int(__import__('os').environ['SHARD_FIXTURE_EXIT']))\n")
                script.chmod(0o755)
                self.assertEqual([[call[1:] for call in self.run_step(job, name)]
                                  for job, name in steps], expected)
                for (job, name), calls in zip(steps, expected):
                    if calls:
                        self.run_step(job, name, expected_status=7)
                script.unlink()

    # Modeled hosted timings, in minutes, for the build-plus-shard recovery path.
    CHECK_WAITER_ENTRY = 7
    MODELED_BUILD = 24
    MODELED_SHARD_WORK = 2
    MODELED_CHECKS = 10
    OBSERVATION_MARGIN = 1

    def check_early_deadline_budget(self, jobs, wait_seconds):
        """Model simultaneous starts, no queue delay, and near-cap successful jobs."""
        build_cap = jobs["test-build"]["timeout-minutes"]
        shard_cap = jobs["test-1"]["timeout-minutes"]
        finish = build_cap - 0.25 + shard_cap - 0.25
        cutoff = min(jobs["ci"]["timeout-minutes"], wait_seconds / 60)
        self.assertGreaterEqual(cutoff, finish + self.OBSERVATION_MARGIN,
                                "an immediately started wait needs time to observe the near-cap shard")
        return finish, cutoff

    def check_deadline_budget(self, jobs, wait_seconds, build_minutes=None):
        """Assert a stalled-then-resumed archive download reports inside the Check deadline.

        Replays the pinned YAML: the parallel attempt stalls to its timeout, the retry uses its
        whole step limit, and the shard then does its other work. Returns the shard's finish
        minute and the Check cutoff."""
        steps = {step.get("name"): step for step in jobs["test-1"]["steps"]}
        recovery = sum(steps[name]["timeout-minutes"] for name in (self.ATTEMPT_1_NAME, self.RETRY_NAME))
        finish = ((self.MODELED_BUILD if build_minutes is None else build_minutes)
                  + recovery + self.MODELED_SHARD_WORK)
        cutoff = min(jobs["ci"]["timeout-minutes"], self.CHECK_WAITER_ENTRY + wait_seconds / 60)
        self.assertLessEqual(
            finish, cutoff,
            f"a shard whose archive download recovers in its retry finishes at minute {finish:g} "
            f"but the required Check gives up at minute {cutoff:g} (its job cap or its wait)")
        return finish, cutoff

    def wait_timeout_seconds(self, jobs):
        [wait] = self.run_step(jobs["ci"], "Await the test build and nextest shards")
        self.assertEqual(wait[1], "--timeout-seconds")
        return float(wait[2])

    def test_check_deadline_covers_the_build_and_the_shard_archive_recovery(self):
        jobs = self.document["jobs"]
        wait_seconds = self.wait_timeout_seconds(jobs)
        finish, cutoff = self.check_deadline_budget(jobs, wait_seconds)
        self.assertGreater(finish, 40, "the modeled recovery must exercise the retry path")
        # No minimum check duration is guaranteed before the wait starts.
        chain = jobs["test-build"]["timeout-minutes"] + jobs["test-1"]["timeout-minutes"]
        self.assertLessEqual(chain + self.OBSERVATION_MARGIN, wait_seconds / 60,
                             "the immediately started wait must cover both caps and observation")
        self.check_early_deadline_budget(jobs, wait_seconds)
        self.assertLess(self.MODELED_CHECKS + wait_seconds / 60, jobs["ci"]["timeout-minutes"],
                        "the wait must end before the Check job cap, so it reports rather than is cancelled")
        for job_id, job in jobs.items():
            if job_id.startswith("test-") and job_id != "test-build":
                self.assertLessEqual(job["timeout-minutes"], jobs["test-1"]["timeout-minutes"],
                                     f"{job_id} must fit the chain bounded above")

    def test_check_deadline_rejects_the_captured_regression(self):
        jobs = self.document["jobs"]
        wait_seconds = self.wait_timeout_seconds(jobs)

        def variant(retry_minutes, check_minutes, wait=wait_seconds):
            copied = copy.deepcopy(jobs)
            copied["ci"]["timeout-minutes"] = check_minutes
            for step in copied["test-1"]["steps"]:
                if step.get("name") == self.RETRY_NAME:
                    step["timeout-minutes"] = retry_minutes
            return self.check_deadline_budget(copied, wait)

        # A recovery that ends at the Check job's cap passes; five more minutes do not (ORB-36066).
        self.assertEqual(variant(17, 45), (45, 45))
        with self.assertRaises(AssertionError):
            variant(22, 45)
        # A wait that is too short ends the Check earlier even when its job cap is large.
        with self.assertRaises(AssertionError):
            variant(22, 85, wait=2400)

        # The former 70-minute wait fails even though both jobs finish within their caps.
        with self.assertRaises(AssertionError):
            self.check_early_deadline_budget(jobs, 4200)
        finish, cutoff = self.check_early_deadline_budget(jobs, wait_seconds)
        self.assertEqual(finish, 74.5)
        self.assertGreaterEqual(cutoff, finish + self.OBSERVATION_MARGIN)

    def test_shard_toolchain_installs_beside_the_checkout_and_download(self):
        # [ORB-28514] The pinned toolchain install runs in the background from
        # the first step after the build gate; the step that joins it precedes
        # every step that needs cargo, and a failed install fails the job there.
        channel = re.search(r'channel\s*=\s*"([^"]+)"', (ROOT / "rust-toolchain.toml").read_text()).group(1)
        for job_id in ("test-1", "test-partition-11"):
            job = self.document["jobs"][job_id]
            names = [step.get("name") or step.get("uses") for step in job["steps"]]
            self.assertFalse([step for step in job["steps"]
                              if str(step.get("uses", "")).startswith("dtolnay/rust-toolchain@")],
                             "the shard installs its toolchain through the background steps")
            start = names.index("Start the pinned toolchain install")
            finish = names.index("Finish the pinned toolchain install")
            self.assertEqual(start, 1, "the install starts right after the build gate")
            for overlapped in (self.ATTEMPT_1_NAME, self.RETRY_NAME,
                               "Start nextest archive extraction"):
                self.assertLess(start, names.index(overlapped))
                self.assertLess(names.index(overlapped), finish)
            for needs_cargo in ("Install cargo-nextest", "Finish nextest archive extraction", "Run nextest shard",
                                "Linux sandbox/policy enforcement gate"):
                self.assertLess(finish, names.index(needs_cargo), needs_cargo)
            steps = {step.get("name"): step for step in job["steps"]}
            self.assertIn(f"rustup toolchain install {channel} ", steps["Start the pinned toolchain install"]["run"])
            self.assertIn(f"rustup default {channel}", steps["Start the pinned toolchain install"]["run"])

    @unittest.skipUnless(shutil.which("flock"), "requires flock")
    def test_shard_extraction_finish_waits_for_background_extract_and_propagates_status(self):
        job = self.document["jobs"]["test-1"]
        steps = {step.get("name"): step for step in job["steps"]}
        start = steps["Start nextest archive extraction"]["run"]
        finish = steps["Finish nextest archive extraction"]["run"]
        for outcome in ("0", "7"):
            with self.subTest(outcome=outcome):
                root = self.root / f"extract-{outcome}"
                (root / "bin").mkdir(parents=True)
                py = root / "bin/python3"
                py.write_text(
                    '#!/bin/bash\necho "extract $*"\n'
                    'touch "$RUNNER_TEMP/extracting"\n'
                    'for _ in $(seq 1000); do [[ -e "$RUNNER_TEMP/release" ]] && break; sleep 0.01; done\n'
                    f'exit {outcome}\n')
                py.chmod(0o755)
                env = dict(os.environ, RUNNER_TEMP=str(root), NEXTEST_ARCHIVE_PARTS=str(self.ARCHIVE_PARTS),
                           PATH=f"{root / 'bin'}:{os.environ['PATH']}")
                started = subprocess.run(["bash", "-e", "-c", start], cwd=root, env=env, text=True,
                                         capture_output=True, timeout=10)
                self.assertEqual(started.returncode, 0, started.stdout + started.stderr)
                deadline = time.monotonic() + 10
                while not (root / "extracting").exists() and time.monotonic() < deadline:
                    time.sleep(0.01)
                self.assertTrue((root / "extracting").exists(), "extraction runs in the background")
                self.assertFalse((root / "archive-extract/status").exists())
                waiting = subprocess.Popen(["bash", "-e", "-c", finish], cwd=root, env=env, text=True,
                                           stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                try:
                    with self.assertRaises(subprocess.TimeoutExpired):
                        waiting.wait(timeout=0.3)
                finally:
                    (root / "release").touch()
                stdout, stderr = waiting.communicate(timeout=10)
                self.assertEqual(waiting.returncode, int(outcome), stdout + stderr)
                self.assertIn("ci-repack-nextest.py extract", stdout)
        lost = self.root / "extract-lost"
        (lost / "archive-extract").mkdir(parents=True)
        (lost / "archive-extract/lock").touch()
        (lost / "archive-extract/output").touch()
        completed = subprocess.run(["bash", "-e", "-c", finish], cwd=lost, text=True, capture_output=True,
                                   timeout=10, env=dict(os.environ, RUNNER_TEMP=str(lost)))
        self.assertEqual(completed.returncode, 1)
        self.assertIn("without an exit status", completed.stderr)

    @unittest.skipUnless(shutil.which("flock"), "requires flock")
    def test_shard_toolchain_finish_waits_for_the_install_and_propagates_its_status(self):
        job = self.document["jobs"]["test-1"]
        steps = {step.get("name"): step for step in job["steps"]}
        start, finish = (steps[f"{verb} the pinned toolchain install"]["run"] for verb in ("Start", "Finish"))
        channel = re.search(r'channel\s*=\s*"([^"]+)"', (ROOT / "rust-toolchain.toml").read_text()).group(1)
        for outcome in ("0", "7"):
            with self.subTest(outcome=outcome):
                root = self.root / f"toolchain-{outcome}"
                (root / "bin").mkdir(parents=True)
                # The stub records its argv, then holds the install open until released.
                rustup = root / "bin/rustup"
                rustup.write_text(
                    '#!/bin/bash\necho "rustup $*"\n'
                    'if [[ "$1" == toolchain ]]; then\n'
                    '  touch "$RUNNER_TEMP/installing"\n'
                    '  for _ in $(seq 1000); do [[ -e "$RUNNER_TEMP/release" ]] && break; sleep 0.01; done\n'
                    f'  exit {outcome}\nfi\n')
                rustup.chmod(0o755)
                rustc = root / "bin/rustc"
                rustc.write_text('#!/bin/bash\necho "rustc $*"\n')
                rustc.chmod(0o755)
                env = dict(os.environ, RUNNER_TEMP=str(root), PATH=f"{root / 'bin'}:{os.environ['PATH']}")
                started = subprocess.run(["bash", "-e", "-c", start], cwd=root, env=env, text=True,
                                         capture_output=True, timeout=10)
                self.assertEqual(started.returncode, 0, started.stdout + started.stderr)
                deadline = time.monotonic() + 10
                while not (root / "installing").exists() and time.monotonic() < deadline:
                    time.sleep(0.01)
                self.assertTrue((root / "installing").exists(), "the install runs after the step returns")
                self.assertFalse((root / "toolchain-install/status").exists())
                waiting = subprocess.Popen(["bash", "-e", "-c", finish], cwd=root, env=env, text=True,
                                           stdout=subprocess.PIPE, stderr=subprocess.PIPE)
                try:
                    with self.assertRaises(subprocess.TimeoutExpired):
                        waiting.wait(timeout=0.3)
                finally:
                    (root / "release").touch()
                stdout, stderr = waiting.communicate(timeout=10)
                self.assertEqual(waiting.returncode, int(outcome), stdout + stderr)
                self.assertIn(f"rustup toolchain install {channel} --profile minimal --no-self-update",
                              stdout.splitlines())
                if outcome == "0":
                    self.assertIn(f"rustup default {channel}", stdout.splitlines())
                    self.assertIn("rustc --version --verbose", stdout)
                else:
                    self.assertNotIn("rustup default", stdout, "a failed install never becomes the default")
        # A start that died before recording a status fails the join.
        lost = self.root / "toolchain-lost"
        (lost / "toolchain-install").mkdir(parents=True)
        (lost / "toolchain-install/lock").touch()
        (lost / "toolchain-install/output").touch()
        completed = subprocess.run(["bash", "-e", "-c", finish], cwd=lost, text=True, capture_output=True,
                                   timeout=10, env=dict(os.environ, RUNNER_TEMP=str(lost)))
        self.assertEqual(completed.returncode, 1)
        self.assertIn("without an exit status", completed.stderr)

    def test_repack_and_shard_failures_remain_failed_workflow_steps(self):
        for job, step in (("test-build", "Pack nextest archive for transfer"),
                          ("test-partition-2", "Run nextest shard"),
                          ("test-1", "Run nextest shard")):
            with self.subTest(step=step):
                self.run_step(self.document["jobs"][job], step, expected_status=7)
        with self.subTest(step="Start/Finish nextest archive extraction"):
            self.run_extract_steps(self.document["jobs"]["test-1"], expected_status=7)

    def test_an_affected_crates_archive_passes_empty_partitions_and_gates_only_orbit_exec(self):
        jobs = self.document["jobs"]
        for job_id, step in (("test-1", "Run nextest shard"), ("test-2", "Run nextest shard"),
                             ("test-3", "Run nextest shard"), ("test-extra", "Run nextest shard"),
                             ("test-partition-2", "Run nextest shard"),
                             ("test-partition-6", "Run nextest shard"),
                             ("test-partition-7", "Run nextest shard"),
                             ("test-partition-8", "Run nextest shard"),
                             *[(f"test-partition-{k}", "Run nextest shard") for k in range(9, 14)]):
            with self.subTest(job=job_id):
                [nextest] = self.run_step(jobs[job_id], step)
                # The full archive's partition guard fails the test build on an
                # empty shard, so only an affected-crates archive relies on this.
                self.assertEqual(nextest[nextest.index("--no-tests") + 1], "pass")
        gate = next(step for step in jobs["test-1"]["steps"]
                    if step.get("name") == "Linux sandbox/policy enforcement gate")
        for shard, mode, runs in (("1", "full", True), ("1", "", True), ("2", "full", False),
                                  ("extra", "full", False),
                                  ("1", "affected:orbit-cli,orbit-web", False),
                                  ("1", "affected:orbit-cli,orbit-core,orbit-policy,orbit-tools", False),
                                  ("1", "affected:orbit-cli,orbit-exec,orbit-tools", True)):
            with self.subTest(shard=shard, mode=mode):
                self.assertEqual(evaluate(gate["if"], "pull_request", bindings={SCOPE: mode, "env.SHARD": shard}),
                                 runs, "the sandbox gate runs on the full archive and whenever orbit-exec changed")

    # Measured on a typical managed worktree under `.orbit/tmp/orbit-qa-full-*/tmp`.
    SWEEP_TMPDIR_MIN_LENGTH = 141
    HOSTED_RUNNER_CHECKOUT = Path("/home/runner/work/orbit/orbit")

    def check_nextest_tmpdir_record(self):
        [record] = [json.loads(line) for line in self.tmpdir_records.read_text().splitlines()]
        tmpdir = record["tmpdir"]
        self.assertTrue(tmpdir, "Run nextest shard must set TMPDIR")
        self.assertTrue(record["exists"], f"Run nextest shard must create TMPDIR before running nextest: {tmpdir!r}")
        tmpdir_path = Path(tmpdir)
        self.assertTrue(tmpdir_path.is_absolute(), f"TMPDIR must be an absolute path: {tmpdir!r}")
        resolved = tmpdir_path.resolve()
        checkout = self.root.resolve()
        scratch_root = (checkout / ".orbit/tmp").resolve()
        self.assertTrue(
            resolved.is_relative_to(scratch_root),
            f"TMPDIR {tmpdir!r} must be inside {scratch_root}",
        )
        self.assertGreaterEqual(
            len(tmpdir),
            self.SWEEP_TMPDIR_MIN_LENGTH,
            f"TMPDIR {tmpdir!r} ({len(tmpdir)} bytes) must be at least {self.SWEEP_TMPDIR_MIN_LENGTH} bytes",
        )
        hosted_path = str(self.HOSTED_RUNNER_CHECKOUT / resolved.relative_to(checkout))
        self.assertGreaterEqual(
            len(hosted_path),
            self.SWEEP_TMPDIR_MIN_LENGTH,
            f"hosted runner TMPDIR {hosted_path!r} ({len(hosted_path)} bytes) must be at least "
            f"{self.SWEEP_TMPDIR_MIN_LENGTH} bytes",
        )

    def check_nextest_tmpdir(self, job):
        self.run_step(job, "Run nextest shard")
        self.check_nextest_tmpdir_record()

    def test_nextest_shard_accepts_nested_tmpdir_and_rejects_missing_variants(self):
        jobs = self.document["jobs"]
        for job_id in ("test-1", "test-partition-13"):
            with self.subTest(job=job_id):
                self.check_nextest_tmpdir(jobs[job_id])

        def mutate_nextest_run(replacement):
            variant = copy.deepcopy(jobs["test-1"])
            step = next(item for item in variant["steps"] if item.get("name") == "Run nextest shard")
            step["run"] = replacement
            return variant

        base_run = next(item for item in jobs["test-1"]["steps"] if item.get("name") == "Run nextest shard")["run"]
        base_lines = base_run.splitlines()
        # Excise the whole nested-TMPDIR setup block (nested_root= through
        # export TMPDIR, including the while...done loop) so the variants
        # stay valid bash: filtering by substring leaves a stray `done`.
        block_start = next(i for i, line in enumerate(base_lines) if "nested_root=" in line)
        block_end = next(i for i, line in enumerate(base_lines) if "export TMPDIR" in line)
        without_tmpdir = "\n".join(base_lines[:block_start] + base_lines[block_end + 1 :]) + "\n"
        outside_checkout = 'export TMPDIR="/tmp"\n' + without_tmpdir
        uncreated_dir = (
            'export TMPDIR="$PWD/.orbit/tmp/orbit-qa-full-hosted/'
            'qa-sweep-pad-0000000000000000000/qa-sweep-pad-1111111111111111111/'
            'qa-sweep-pad-2222/missing/tmp"\n' + without_tmpdir
        )
        too_short = 'mkdir -p "$PWD/.orbit/tmp/short"\nexport TMPDIR="$PWD/.orbit/tmp/short"\n' + without_tmpdir

        for name, script, message in (
            ("without_tmpdir", without_tmpdir, "must set TMPDIR"),
            ("outside_checkout", outside_checkout, "must be inside"),
            ("uncreated_dir", uncreated_dir, "must create TMPDIR"),
            ("too_short", too_short, "must be at least"),
        ):
            with self.subTest(variant=name):
                self.run_step(mutate_nextest_run(script), "Run nextest shard")
                with self.assertRaisesRegex(AssertionError, message):
                    self.check_nextest_tmpdir_record()


@unittest.skipIf(yaml is None, "PyYAML not installed; the workflow guard skips locally without it")
class ChangeScopeTests(unittest.TestCase):
    """Run scripts/ci-change-scope.sh against a stub `gh` serving recorded API
    answers and a stub `cargo` reporting the recorded crate graph
    (scripts/fixtures/ci-crate-graph.json), and check the ci.yml jobs each
    resulting mode admits."""

    SHA = "a" * 40
    HEAD = "b" * 40
    BEFORE = "c" * 40
    SUITE = 900

    def setUp(self):
        temporary = tempfile.TemporaryDirectory(dir=SCRATCH_ROOT, prefix="change-scope-")
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.routes = self.root / "routes.json"
        self.requests = self.root / "requests.jsonl"
        self.output = self.root / "output"
        gh = self.root / "bin/gh"
        gh.parent.mkdir()
        # The stub answers `gh api [--paginate] <path>` from the routes file;
        # an unrouted path fails like an API error.
        gh.write_text(f"""#!{sys.executable}
import json, sys
args = [arg for arg in sys.argv[1:] if arg not in ("api", "--paginate")]
with open({str(self.requests)!r}, "a") as requests:
    requests.write(json.dumps(args) + "\\n")
routes = json.load(open({str(self.routes)!r}))
if args and args[0] in routes:
    print(json.dumps(routes[args[0]]))
else:
    sys.exit(1)
""")
        gh.chmod(0o755)
        # The scope job reads the merge ref's Cargo metadata. The stub builds
        # it from the recorded graph, rooted at this checkout as Cargo would be.
        cargo = self.root / "bin/cargo"
        cargo.write_text(f"""#!{sys.executable}
import json, os, sys
assert sys.argv[1] == "metadata", sys.argv
graph = json.load(open(os.environ["FIXTURE_CRATE_GRAPH"]))["crates"]
crate = lambda name: os.path.join({str(ROOT)!r}, "crates", name)
print(json.dumps(dict(workspace_members=sorted(graph), packages=[
    dict(id=name, name=name, manifest_path=os.path.join(crate(name), "Cargo.toml"), targets=[],
         dependencies=[dict(name=dependency, path=crate(dependency)) for dependency in dependencies])
    for name, dependencies in graph.items()])))
""")
        cargo.chmod(0o755)
        self.graph = str(ROOT / "scripts/fixtures/ci-crate-graph.json")
        self.assertIsNotNone(shutil.which("jq"), "the scope script requires jq, as on the hosted runner")

    def classify(self, event, routes, *, graph=None, **env):
        self.routes.write_text(json.dumps(routes))
        self.requests.write_text("")
        self.output.write_text("")
        result = self_test_hang.run(
            [str(ROOT / "scripts/ci-change-scope.sh")], step="change-scope", cwd=self.root,
            env=dict(PATH=f"{self.root / 'bin'}:{os.environ['PATH']}", LANG="C", GH_REPO="o/r",
                     EVENT=event, GITHUB_OUTPUT=str(self.output),
                     FIXTURE_CRATE_GRAPH=graph or self.graph, **env),
            text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        [line] = self.output.read_text().splitlines()
        self.last_log = result.stdout
        self.last_requests = [json.loads(line) for line in self.requests.read_text().splitlines()]
        return line.removeprefix("mode=")

    def pull_request(self, *paths, count=None, graph=None):
        files = [{"filename": path} for path in paths]
        return self.classify("pull_request", {
            "repos/o/r/pulls/7": {"changed_files": len(paths) if count is None else count},
            "repos/o/r/pulls/7/files?per_page=100": files,
        }, PR="7", graph=graph)

    def push(self, *paths, same_tree=False, head_passed=True, before_check="success", head_scope="full"):
        routes = {
            f"repos/o/r/git/commits/{self.SHA}": {"tree": {"sha": "t1"}},
            f"repos/o/r/commits/{self.SHA}/pulls": [
                {"merged_at": "2026-10-18T00:00:00Z", "merge_commit_sha": self.SHA, "head": {"sha": self.HEAD}}],
            f"repos/o/r/git/commits/{self.HEAD}": {"tree": {"sha": "t1" if same_tree else "t2"}},
            f"repos/o/r/commits/{self.HEAD}/check-runs?check_name=Check%20%2F%20Clippy%20%2F%20Test&filter=latest":
                {"check_runs": [{"conclusion": "success" if head_passed else "failure",
                                 "app": {"slug": "github-actions"}, "check_suite": {"id": self.SUITE}}]},
            # The head's Change scope runs: an older full run in another suite,
            # then the passing run's own, whose notice says what it tested.
            f"repos/o/r/commits/{self.HEAD}/check-runs?check_name=Change%20scope&filter=all":
                {"check_runs": [{"id": 41, "app": {"slug": "github-actions"}, "check_suite": {"id": self.SUITE - 1}},
                                {"id": 42, "app": {"slug": "github-actions"}, "check_suite": {"id": self.SUITE}}]},
            "repos/o/r/check-runs/41/annotations": [{"title": "Test selection", "message": "full"}],
            "repos/o/r/check-runs/42/annotations":
                [] if head_scope is None else [{"title": "Test selection", "message": head_scope}],
            f"repos/o/r/compare/{self.BEFORE}...{self.SHA}":
                {"status": "ahead", "files": [{"filename": path} for path in paths]},
        }
        if before_check != "api_error":
            pending = before_check in ("queued", "in_progress")
            routes[f"repos/o/r/commits/{self.BEFORE}/check-runs?check_name=Check%20%2F%20Clippy%20%2F%20Test&filter=latest"] = {
                "check_runs": [] if before_check is None else [{
                    "status": before_check if pending else "completed",
                    "conclusion": None if pending else before_check,
                    "app": {"slug": "github-actions"},
                }],
            }
        return self.classify("push", routes, SHA=self.SHA, BEFORE=self.BEFORE)

    def test_pull_request_scope(self):
        self.assertEqual(self.pull_request("README.md", "docs/guide.md"), "docs")
        # Markdown compiled into a crate or mirrored into the plugin is code,
        # and orbit-cli's tests read the configuration reference page.
        # Every selection adds the always-run security and recovery crates.
        # Ordinary skill edits select orbit-core and its dependents, while both
        # copies of run-debugging-delivery-holds.md are also read by orbit-types
        # and still select the full suite.
        core_scope = self.pull_request("crates/orbit-core/src/lib.rs")
        self.assertEqual(self.pull_request("docs/guide.md", "crates/orbit-core/assets/skills/x.md"), core_scope)
        self.assertEqual(self.pull_request("plugin/skills/x.md"), core_scope)
        self.assertEqual(
            self.pull_request("crates/orbit-core/assets/skills/orbit-orchestrate/references/run-debugging-delivery-holds.md"),
            "full")
        self.assertEqual(
            self.pull_request("plugin/skills/orbit-orchestrate/references/run-debugging-delivery-holds.md"),
            "full")
        self.assertEqual(self.pull_request("plugin/plugin.json"), "full")
        # A governed tool added to orbit-tools still selects orbit-mcp's
        # task_route boundary test and orbit-cli's tool goldens.
        selected = self.pull_request("crates/orbit-tools/src/lib.rs").removeprefix("affected:").split(",")
        self.assertTrue({"orbit-mcp", "orbit-cli", "orbit-tools"} <= set(selected), selected)
        self.assertEqual(self.pull_request("website/src/content/docs/reference/config.md"),
                         "affected:orbit-cli,orbit-exec,orbit-policy,orbit-store")
        # The retired resident-mandates page has no Cargo reader, so it is docs-only.
        self.assertEqual(self.pull_request("website/src/content/docs/reference/resident-mandates.md"), "docs")
        # The live environment and scripted-QA recipes still select orbit-cli's tests.
        for path in ("docs/config/01-environment.md", "docs/development/qa.md"):
            self.assertEqual(self.pull_request(path),
                             "affected:orbit-cli,orbit-exec,orbit-policy,orbit-store")
        # A path no crate reads runs the always-run crates alone.
        self.assertEqual(self.pull_request("scripts/qa/qa-full-sweep-inventory.json"),
                         "affected:orbit-exec,orbit-policy,orbit-store")
        # The unit-test ratchet's baseline is read only by its always-run
        # guard, and no CI job reads the plugin's eval cases.
        for path in ("scripts/test-guards/unit-test-baseline.json",
                     "scripts/architecture/too-many-arguments-baseline.json",
                     "scripts/rust-style/rust-source-order-baseline.tsv",
                     "scripts/test-guards/test-child-runner-allowlist.json",
                     "scripts/test-guards/test-shell-waits-allowlist.json",
                     "scripts/dashboard/dashboard-css-literals-baseline.json",
                     "scripts/docs/removed-dashboard-labels-allowlist.json",
                     "scripts/docs/removed-code-identifiers-allowlist.json",
                     "plugin/evals/README.md",
                     "plugin/evals/file-task/graders/add-has-acceptance.md"):
            self.assertEqual(self.pull_request(path), "affected:orbit-exec,orbit-policy,orbit-store")
        self.assertEqual(self.pull_request("scripts/test-guards/unit-test-baseline.json", "crates/orbit-store/src/lib.rs"),
                         self.pull_request("crates/orbit-store/src/lib.rs"))
        # The UX rules, their lib helpers, README and Node tests have no
        # Cargo reader. The sweep script is also read by orbit-core tests.
        # run.mjs is undeclared and stays a full run.
        always_run = "affected:orbit-exec,orbit-policy,orbit-store"
        self.assertEqual(self.pull_request("scripts/qa/test-qa-full-sweep.py"), core_scope)
        self.assertEqual(self.pull_request("scripts/ux-rules/cli/mcp-cli-parity.mjs"), always_run)
        self.assertEqual(self.pull_request("scripts/ux-rules/tests/implementer-detail-browser.test.mjs"),
                         always_run)
        self.assertEqual(self.pull_request("scripts/ux-rules/lib/cli-context.mjs"), always_run)
        self.assertEqual(self.pull_request("scripts/ux-rules/lib/manifest.mjs"), always_run)
        self.assertEqual(self.pull_request("scripts/ux-rules/lib/ui-context.mjs"), always_run)
        self.assertEqual(self.pull_request("scripts/ux-rules/ui/cramped-wrap.mjs"), always_run)
        self.assertEqual(self.pull_request("scripts/ux-rules/run.mjs"), "full")
        # Markdown that a scripts/test-* self-test reads is code too: test-release-promotion.py
        # executes RELEASING.md's procedures and test-qa-full-sweep.py digests npm/README.md.
        self.assertEqual(self.pull_request("RELEASING.md"), "full")
        self.assertEqual(self.pull_request("RELEASING.md", "README.md"), "full")
        self.assertEqual(self.pull_request("npm/README.md"), "full")
        # test-pilot-fixtures.py reads the task-pilot instruction-core spec.
        spec = "docs/design/task-pilot/specs/instruction-core.md"
        self.assertEqual(self.pull_request(spec), "full")
        self.assertEqual(self.pull_request(spec, "README.md"), "full")
        # ci-guardrails.sh selects its self-tests for the vendored standards and the
        # root agent guides, so a docs-only run would never execute them.
        for path in ("docs/standards/STD-01-cli-surface/STD-01.md", "AGENTS.md", "CLAUDE.md"):
            self.assertEqual(self.pull_request(path), "full", path)
            self.assertEqual(self.pull_request(path, "README.md"), "full", path)
        self.assertEqual(self.pull_request("RELEASING.md", "crates/orbit-cli/src/main.rs"),
                         "affected:orbit-cli,orbit-exec,orbit-policy,orbit-store")
        # A listing that disagrees with the reported count is not trusted.
        self.assertEqual(self.pull_request("docs/guide.md", count=2), "full")
        self.assertEqual(self.classify("pull_request", {}, PR="7"), "full", "an API error runs the full gate")

    def test_pull_request_test_selection(self):
        engine_scope = self.pull_request("crates/orbit-engine/src/lib.rs")
        selections = {
            "leaf crate": (["crates/orbit-cli/src/main.rs", "docs/guide.md"],
                           "affected:orbit-cli,orbit-exec,orbit-policy,orbit-store"),
            "mid-graph crate": (["crates/orbit-mcp/src/lib.rs"],
                                "affected:orbit-cli,orbit-cmd,orbit-exec,orbit-mcp,orbit-policy,"
                                "orbit-store,orbit-web"),
            "core crate": (["crates/orbit-types/src/lib.rs"], "full"),
            "workspace-level file": (["crates/orbit-cli/src/main.rs", "Cargo.lock"], "full"),
            "toolchain file": (["crates/orbit-cli/src/main.rs", "rust-toolchain.toml"], "full"),
            "member manifest": (["crates/orbit-cli/Cargo.toml"], "full"),
            "non-crate path": (["crates/orbit-cli/src/main.rs", "scripts/ci/ci-guardrails.sh"], "full"),
            "workflow": (["crates/orbit-cli/src/main.rs", ".github/workflows/ci.yml"], engine_scope),
            "path no crate owns": (["crates/orbit-retired/src/lib.rs"], "full"),
            # Read across crates by tests the dependency graph cannot see.
            "cross-crate fixture": (["crates/orbit-web/assets/dashboard/vendor/marked.umd.js"],
                                    "affected:orbit-cli,orbit-cmd,orbit-exec,orbit-mcp,orbit-policy,"
                                    "orbit-store,orbit-web"),
            "cross-crate asset": (["crates/orbit-core/assets/activities/task_pilot.yaml"],
                                  "affected:orbit-cli,orbit-cmd,orbit-core,orbit-engine,orbit-exec,"
                                  "orbit-policy,orbit-runtime,orbit-store,orbit-web"),
        }
        for case, (paths, mode) in selections.items():
            with self.subTest(case=case):
                self.assertEqual(self.pull_request(*paths), mode)
                full_notice = "::notice title=Test selection::full" in self.last_log
                self.assertEqual(full_notice, mode == "full",
                                 "only a run that tests every crate may let a push skip its tree")
        self.assertEqual(self.pull_request("crates/orbit-cli/src/main.rs", graph=str(self.root / "missing.json")),
                         "full", "a selection error runs the full suite")
        self.assertIn("::notice title=Test selection::full", self.last_log)

    def test_reused_live_count_avoids_duplicate_read_and_fails_full(self):
        files = "repos/o/r/pulls/7/files?per_page=100"
        routes = {"repos/o/r/pulls/7": {"changed_files": 1}, files: [{"filename": "README.md"}]}
        for count, expected, requests in (("1", "docs", [[files]]), ("2", "full", [[files]]),
                                          ("", "full", []), ("unknown", "full", []),
                                          ("3000", "full", [])):
            with self.subTest(count=count):
                self.assertEqual(self.classify("pull_request", routes, PR="7", PR_CHANGED_FILES=count), expected)
                self.assertEqual(self.last_requests, requests,
                                 "reusing a live read must not spend another PR-object API request")

    def test_push_scope(self):
        self.assertEqual(self.push("crates/orbit-core/src/lib.rs", same_tree=True), "skip")
        self.assertEqual(self.push("crates/orbit-core/src/lib.rs"), "full",
                         "a merged tree the PR never tested runs the full gate")
        self.assertEqual(self.push("crates/orbit-core/src/lib.rs", same_tree=True, head_passed=False), "full")
        # The head passed on its affected crates only, or its run left no notice.
        for head_scope in ("affected:orbit-cli", None):
            with self.subTest(head_scope=head_scope):
                self.assertEqual(self.push("crates/orbit-cli/src/main.rs", same_tree=True, head_scope=head_scope),
                                 "full", "a push tests every crate the merged PR did not")
        self.assertEqual(self.push("docs/guide.md"), "docs")
        # A push whose Markdown delta a self-test reads runs the full gate, as a pull request does.
        self.assertEqual(self.push("RELEASING.md"), "full")
        self.assertEqual(self.push("README.md", "RELEASING.md"), "full")
        self.assertEqual(self.push("npm/README.md"), "full")
        self.assertEqual(self.push("docs/design/task-pilot/specs/instruction-core.md"), "full")
        for path in ("docs/standards/STD-01-cli-surface/STD-01.md", "AGENTS.md", "CLAUDE.md"):
            self.assertEqual(self.push(path), "full", path)
        self.assertEqual(self.classify("push", {}, SHA=self.SHA, BEFORE=self.BEFORE), "full")

    def test_cargo_read_markdown_is_not_docs_only(self):
        """Every Markdown path FILE_READERS names stays out of docs mode.

        The classifier derives that exclusion from the list, so a new reader
        fails here until both sides agree. docs/design/auto-tasks/1_overview.md
        selects the same crates as an orbit-core change; a push of it is full.
        """
        import importlib.util
        spec = importlib.util.spec_from_file_location(
            "ci_test_affected", ROOT / "scripts/ci/ci-test-affected.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        core_scope = self.pull_request("crates/orbit-core/src/lib.rs")
        saw_overview = False
        for prefix, _readers in module.FILE_READERS:
            text = prefix.as_posix()
            if text.startswith(("crates/", "plugin/")):
                continue
            if text.endswith(".md"):
                candidates = [text]
            elif (ROOT / prefix).is_dir():
                candidates = [f"{text}/cargo-read.md"]
            else:
                continue
            for candidate in candidates:
                with self.subTest(path=candidate):
                    self.assertNotEqual(self.pull_request(candidate), "docs")
                    self.assertNotEqual(self.push(candidate), "docs")
            if text == "docs/design/auto-tasks/1_overview.md":
                saw_overview = True
                self.assertEqual(self.pull_request(text), core_scope)
                self.assertEqual(self.push(text), "full")
        self.assertTrue(saw_overview, "FILE_READERS no longer names the auto-task overview")

    def test_markdown_self_test_inputs_are_not_docs_only(self):
        """Every Markdown path ci-guardrails.sh runs its self-tests for stays
        out of docs mode, so the two path lists cannot drift apart.

        The guardrails classifier lists its inputs in one case arm.
        An exact `.md` entry is probed as written. A glob
        over a content tree (docs/standards/*, npm/*, plugin/*) is probed with a
        Markdown file beneath it. Globs over code and tooling trees hold no
        self-test Markdown input and are not probed.
        """
        text = (ROOT / "scripts/ci/ci-self-test-inputs.sh").read_text()
        start = text.index("scripts/* | .github/*")
        arm = text[start:text.index(")", start)]
        patterns = [item.strip() for item in arm.replace("\\\n", " ").split("|")]
        code_trees = ("scripts/", ".github/", ".cargo/", ".agents/", ".claude-plugin/")
        candidates = []
        for pattern in patterns:
            if pattern.endswith(".md"):
                candidates.append(pattern)
            elif pattern.endswith("/*") and not pattern.startswith(code_trees):
                candidates.append(pattern[:-1] + "probe.md")
        self.assertIn("docs/design/task-pilot/specs/instruction-core.md", candidates)
        self.assertIn("docs/standards/probe.md", candidates)
        for candidate in candidates:
            with self.subTest(path=candidate):
                self.assertNotEqual(self.pull_request(candidate), "docs")
                self.assertNotEqual(self.push(candidate), "docs")

    def test_docs_push_after_untested_before_runs_full_gate(self):
        jobs = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())["jobs"]
        # A pending code push may be replaced before its checks even exist.
        # Incomplete, cancelled and skipped checks cannot establish a tested base.
        for check in (None, "queued", "in_progress", "cancelled", "skipped", "failure", "api_error"):
            with self.subTest(before_check=check):
                mode = self.push("docs/guide.md", before_check=check)
                self.assertEqual(mode, "full", "a Markdown delta cannot hide untested code in BEFORE")
                admitted = {name for name, job in jobs.items() if name != "pr-state" and evaluate(
                    job["if"], "push", dependency_skipped=True, bindings={SCOPE: mode})}
                self.assertEqual(admitted, {"scope", "ci", "guardrails", "guardrails-qa", "apple-target", "test-build", "test-1", "test-2",
                                            "test-3", "test-extra", "test-partition-2",
                                            "test-partition-6", "test-partition-7", "test-partition-8", "test-partition-9", "test-partition-10", "test-partition-11", "test-partition-12", "test-partition-13"})
        self.assertEqual(self.push("docs/guide.md", same_tree=True, before_check="cancelled"), "skip",
                         "an exact tree that passed on the PR head is safe independently of BEFORE")

    def test_validated_push_admits_seeders_even_after_a_superseded_pending_push(self):
        seeds = yaml.safe_load((ROOT / ".github/workflows/ci-cache-seed.yml").read_text())["jobs"]
        original_head = self.HEAD
        for fast_forward in (False, True):
            self.HEAD = self.SHA if fast_forward else original_head
            for before in ("success", "cancelled", "queued", None):
                with self.subTest(fast_forward=fast_forward, previous_push=before):
                    mode = self.push("Cargo.toml", same_tree=True, before_check=before)
                    self.assertEqual(mode, "skip", "the full PR proof establishes validation trust")
                    admitted = {name for name, job in seeds.items() if name != "scope" and
                                evaluate(job["if"], "push", bindings={SCOPE: mode})}
                    self.assertEqual(admitted, {"seed-check", "seed-apple", "seed-build"},
                                     "a replaced pending push cannot prove either archive was saved")
        self.HEAD = original_head

    def test_modes_admit_the_matching_jobs(self):
        document = yaml.safe_load((ROOT / ".github/workflows/ci.yml").read_text())
        jobs = document["jobs"]
        expected = {
            "full": {"scope", "ci", "guardrails", "guardrails-qa", "apple-target", "test-build", "test-1", "test-2", "test-3", "test-extra", "test-partition-2", "test-partition-6", "test-partition-7", "test-partition-8", "test-partition-9", "test-partition-10", "test-partition-11", "test-partition-12", "test-partition-13"},
            "affected:orbit-cli": {"scope", "ci", "guardrails", "guardrails-qa", "apple-target", "test-build", "test-1", "test-2", "test-3", "test-extra", "test-partition-2", "test-partition-6", "test-partition-7", "test-partition-8", "test-partition-9", "test-partition-10", "test-partition-11", "test-partition-12", "test-partition-13"},
            "": {"scope", "ci", "guardrails", "guardrails-qa", "apple-target", "test-build", "test-1", "test-2", "test-3", "test-extra", "test-partition-2", "test-partition-6", "test-partition-7", "test-partition-8", "test-partition-9", "test-partition-10", "test-partition-11", "test-partition-12", "test-partition-13"},
            "docs": {"scope", "docs"},
            "skip": {"scope"},
        }
        for mode, admitted in expected.items():
            for event in ("pull_request", "push"):
                with self.subTest(mode=mode, event=event):
                    actual = {name for name, job in jobs.items() if name != "pr-state" and evaluate(
                        job["if"], event, "open", dependency_skipped=event != "pull_request",
                        bindings={SCOPE: mode})}
                    self.assertEqual(actual, admitted)


@unittest.skipIf(yaml is None, "PyYAML is required to execute workflow controls")
class CoverageReportWorkflowTests(unittest.TestCase):
    """Run the coverage report step with cargo failures under GitHub's bash -e."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(dir=SCRATCH_ROOT, prefix="coverage-report-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.calls = self.root / "calls"
        document = yaml.safe_load((ROOT / ".github/workflows/coverage.yml").read_text())
        self.step = next(step for step in document["jobs"]["coverage"]["steps"]
                         if step.get("name") == "Render lcov report")
        cargo = self.bin / "cargo"
        cargo.write_text("""#!/bin/sh
calls=0
if [ -f "$FIXTURE_CALLS" ]; then
  calls=$(cat "$FIXTURE_CALLS")
fi
calls=$((calls + 1))
printf '%s\\n' "$calls" > "$FIXTURE_CALLS"
if [ "$calls" -eq 1 ]; then
  while IFS= read -r profile; do
    [ -n "$profile" ] || continue
    printf 'warning: %s: invalid instrumentation profile data (file header is corrupt)\\n' "$profile" >&2
  done <<EOF
$FIXTURE_PROFILES
EOF
  exit "$FIRST_STATUS"
fi
exit "$RETRY_STATUS"
""")
        cargo.chmod(0o755)
        self.env = dict(os.environ, PATH=f"{self.bin}:{os.environ['PATH']}",
                        FIXTURE_CALLS=str(self.calls), FIXTURE_PROFILES="",
                        FIRST_STATUS="23", RETRY_STATUS="0", TMPDIR=str(self.root))

    def run_report(self, profile_count, *, retry_status=0, first_status=23):
        if self.calls.exists():
            self.calls.unlink()
        profiles = []
        for number in range(profile_count):
            profile = self.root / f"unreadable {number}.profraw"
            profile.write_text("truncated")
            profiles.append(profile)
        self.env.update(FIXTURE_PROFILES="\n".join(str(profile) for profile in profiles),
                        FIRST_STATUS=str(first_status), RETRY_STATUS=str(retry_status))
        result = self_test_hang.run(
            ["bash", "-e", "-c", self.step["run"]],
            step="Render lcov report", cwd=self.root, env=self.env,
            text=True, capture_output=True)
        calls = int(self.calls.read_text()) if self.calls.exists() else 0
        return result, calls, profiles

    def test_failed_render_drops_one_through_five_profiles_and_returns_retry_status(self):
        for count in range(1, 6):
            with self.subTest(profile_count=count):
                retry_status = 0 if count < 5 else 29
                result, calls, profiles = self.run_report(count, retry_status=retry_status)
                output = result.stdout + result.stderr
                self.assertEqual(result.returncode, retry_status, output)
                self.assertEqual(calls, 2, output)
                self.assertEqual(output.count("::warning::dropping unreadable coverage profile "), count)
                self.assertNotIn("::error::", output)
                for profile in profiles:
                    self.assertFalse(profile.exists(), f"retry must run after removing {profile}")

    def test_failed_render_without_named_profiles_fails_with_first_status(self):
        result, calls, _ = self.run_report(0)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 23, output)
        self.assertEqual(calls, 1, output)
        self.assertIn("::error::report failed with 0 unreadable profiles named (limit 5); not retrying", output)

    def test_failed_render_with_more_than_five_profiles_fails_without_retry(self):
        result, calls, profiles = self.run_report(6)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 23, output)
        self.assertEqual(calls, 1, output)
        self.assertIn("::error::report failed with 6 unreadable profiles named (limit 5); not retrying", output)
        for profile in profiles:
            self.assertTrue(profile.exists(), f"over-limit files must not be removed: {profile}")


if __name__ == "__main__":
    unittest.main()

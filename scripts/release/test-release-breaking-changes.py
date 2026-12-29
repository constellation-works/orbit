#!/usr/bin/env python3
"""Exercise release-breaking-changes.py over MCP snapshots and fixture repositories.

CLI tests build a throwaway Git repository with miniature copies of the
surfaces the detector reads, commit fixture diffs under `[ORB-N]` subjects and
run the script's CLI over the tagged range. Task tags and execution summaries
come from a stub `orbit` binary that serves a JSON fixture.
"""

from collections import Counter
import contextlib
import copy
import itertools
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import textwrap
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
import self_test_hang
from guard_scratch import SCRATCH_ROOT
from release_schema_oracle import INSTANCES, bounded_schema_pairs, schema_accepts_instance

SCRIPT = Path(__file__).resolve().parent / "release-breaking-changes.py"
GIT_LOCATION_ENV = ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY",
                    "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_COMMON_DIR")
# Detached automatic maintenance can outlive the git command that spawned it
# and leave objects/maintenance.lock behind; foreground maintenance finishes
# (and removes its lock) before the command returns.
GIT_FOREGROUND_MAINTENANCE_ARGS = ("-c", "maintenance.autoDetach=false",
                                   "-c", "gc.autoDetach=false")


def git_environment(source):
    """Copy an environment without Git variables that redirect repository access."""
    environment = dict(source)
    for name in GIT_LOCATION_ENV:
        environment.pop(name, None)
    return environment

SCHEMA = "crates/orbit-store/src/driver/sqlite/migration/ledger/registry.rs"
SCHEMA_STATUS = "crates/orbit-store/src/driver/sqlite/host/ledger/status.rs"
LAYOUT = "crates/orbit-store/src/workflow/layout/registry.rs"
GOLDENS = "crates/orbit-cli/tests/help_goldens"
MCP = "crates/orbit-cli/tests/snapshots/mcp_tools_list.json"
TYPES = "crates/orbit-types/src/task/artifacts.rs"
KEYS = "crates/orbit-config/src/registry/key.rs"
LEGACY_KEYS = "crates/orbit-config/src/registry/keys.rs"
ACTIVITY = "crates/orbit-core/assets/activities/sweep.yaml"

ROOT_HELP = """\
orbit <VERSION>

Usage: orbit [OPTIONS] <COMMAND>

Knowledge:
  task        Create, update, and manage tasks
  search      Search tasks and frictions

Options:
      --format <MODE>
          Output format

          Possible values:
          - auto:   Decide from the sink
          - json:   A single JSON document

  -h, --help
          Print help
"""

TASK_HELP = """\
Create, update, and manage tasks

Usage: orbit task [OPTIONS] <COMMAND>

Commands:
  show  Show a task by ID
  list  List tasks

Options:
  -h, --help
          Print help
"""

SHOW_HELP = """\
Show a task by ID

Usage: orbit task show [OPTIONS] <ID>

Arguments:
  <ID>
          Task ID

Options:
      --view <VIEW>
          Projection

          [possible values: full, compact]

      --pretty
          Indent the JSON

      --format <MODE>
          Output format

          [possible values: auto, json]

  -h, --help
          Print help
"""

MCP_TOOLS = [
    {
        "name": "orbit_task_show",
        "description": "Show a task.",
        "inputSchema": {
            "type": "object",
            "properties": {
                "id": {"type": "string", "description": "Task ID"},
                "view": {"type": "string", "enum": ["full", "compact"]},
                "fields": {"type": "array", "items": {"type": "string"}},
            },
            "required": ["id"],
        },
    },
    {
        "name": "orbit_task_list",
        "description": "List tasks.",
        "inputSchema": {"type": "object", "properties": {"limit": {"type": "integer"}}},
    },
]

TYPES_RS = """\
use serde::{Deserialize, Serialize};

/// The persisted task envelope.
/// Older binaries refuse unknown fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskEnvelopeV2 {
    pub id: String,
    /// Tags; see [`crate::task::Task::tags`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum RelationTarget {
    Task { id: String },
    Commit {
        sha: String,
    },
}

/// A display row, never persisted with deny_unknown_fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRow {
    pub id: String,
}
"""

KEYS_RS = """\
pub(crate) const DEPRECATED_CONFIG_KEYS: &[(&str, &str)] = &[
    (
        "operation.review_minutes",
        "translated to review.minutes",
    ),
    ("review.before_pr", REVIEW_TIMING_NOTE),
];
"""

FAKE_ORBIT = """\
#!/usr/bin/env python3
import json, os, sys
tasks = json.load(open(os.environ["FAKE_ORBIT_TASKS"]))
args = sys.argv[1:]
if args[:2] != ["task", "show"] or "--json" not in args:
    sys.exit(2)
fields = args[args.index("--fields") + 1].split(",")
task = tasks.get(args[2])
if task is None:
    print(f"task {args[2]} not found", file=sys.stderr)
    sys.exit(1)
print(json.dumps({key: task.get(key) for key in fields}))
"""


class FixtureRepo:
    def __init__(self, root):
        self.root = Path(root)
        self.root.mkdir()
        self.env = git_environment(dict(
            os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1",
            GIT_AUTHOR_NAME="fixture", GIT_AUTHOR_EMAIL="fixture@example.invalid",
            GIT_COMMITTER_NAME="fixture", GIT_COMMITTER_EMAIL="fixture@example.invalid"))
        self.git("init", "-q", "-b", "agent-main")
        self.write(SCHEMA, "pub const SUPPORTED_SCHEMA_VERSION: u32 = 67;\n")
        self.write(LAYOUT, "pub const SUPPORTED_LAYOUT_VERSION: u32 = 3;\n")
        self.write(f"{GOLDENS}/root.txt", ROOT_HELP)
        self.write(f"{GOLDENS}/task.txt", TASK_HELP)
        self.write(f"{GOLDENS}/task/show.txt", SHOW_HELP)
        self.write_mcp(MCP_TOOLS)
        self.write(TYPES, TYPES_RS)
        self.write(KEYS, KEYS_RS)
        self.write(ACTIVITY, "id: sweep\n")
        self.commit("chore: prepare v0.35.0 release [ORB-1]")
        self.git("tag", "v0.35.0")

    def git(self, *args):
        result = subprocess.run(["git", "-C", str(self.root), *GIT_FOREGROUND_MAINTENANCE_ARGS, *args],
                                env=self.env,
                                capture_output=True, text=True,
                                timeout=self_test_hang.HANG_CEILING_SECONDS)
        if result.returncode != 0:
            raise AssertionError(f"git {args}: {result.stderr}")
        return result.stdout

    def write(self, path, text):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text)

    def read(self, path):
        return (self.root / path).read_text()

    def replace(self, path, old, new):
        text = self.read(path)
        if old not in text:
            raise AssertionError(f"{old!r} not in {path}")
        self.write(path, text.replace(old, new, 1))

    def write_mcp(self, tools):
        self.write(MCP, json.dumps(tools, indent=2) + "\n")

    def mcp(self):
        return json.loads(self.read(MCP))

    def remove(self, path):
        self.git("rm", "-q", path)

    def commit(self, subject):
        self.git("add", "-A")
        self.git("commit", "-q", "--allow-empty", "-m", subject)


TAGS_FIELD = "    pub tags: Vec<String>,\n"
STRING = {"type": "string"}
# First-arm `then` of the fixture conditional contract.
THEN = {"required": ["id"], "propertyNames": {"enum": ["id", "view", "fields"]},
        "properties": {"view": STRING}}
SELECTOR_INTO_ELSE = ("`inputSchema{allOf0}` conditional `if` edited: "
                      "instances it moves into `else` meet a stricter branch")


def schema(**keywords):
    """The fixture `orbit_task_show` input schema with `keywords` overlaid."""
    return {**copy.deepcopy(MCP_TOOLS[0]["inputSchema"]), **keywords}


def with_properties(**added):
    """The fixture input schema with `added` properties beside the existing ones."""
    return schema(properties={**schema()["properties"], **added})


def required(*names):
    return {"required": list(names)}


def typed(*names):
    return [{"type": name} for name in names]


def conditional(when=("fields",), then=THEN, otherwise=("id",), **root):
    return schema(allOf=[{"if": required(*when), "then": then, "else": required(*otherwise)}], **root)


def guarded(when=("request_id",)):
    """Shape of orbit_task_add: a request_id-mode `then`, and an `else` that
    demands `complexity`, which neither the root nor `then` does."""
    return schema(allOf=[{"if": required(*when), "then": required("id", "view"),
                          "else": required("id", "complexity")}])


def payload_arms(then, otherwise, when=("a",)):
    return schema(allOf=[{"if": required(*when), "then": {"properties": {"payload": then}},
                          "else": {"properties": {"payload": otherwise}}}])


def payload_then(then_required=None):
    """A root payload requirement, optionally repeated or extended by a `then`."""
    arm = {"if": required("a"), "else": {"properties": {"payload": required()}}}
    if then_required is not None:
        arm["then"] = {"properties": {"payload": required(*then_required)}}
    return {**with_properties(payload=required("b")), "allOf": [arm]}


def siblings(first_then, second_then, reverse=False):
    arms = [{"if": required("a"), "then": first_then}, {"if": required("b"), "then": second_then}]
    return {"type": "object", "allOf": arms[::-1] if reverse else arms}


class ReleaseBreakingChangesTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="release-breaking-", dir=SCRATCH_ROOT)
        self.addCleanup(self.tmp.cleanup)
        self.repo = FixtureRepo(Path(self.tmp.name) / "repo")
        self.case_ids = itertools.count()
        self.orbit = Path(self.tmp.name) / "orbit"
        self.orbit.write_text(FAKE_ORBIT)
        self.orbit.chmod(0o755)
        self.tasks = Path(self.tmp.name) / "tasks.json"
        self.tasks.write_text("{}")

    def run_cli(self, *args, repo=None, env=None):
        return subprocess.run(
            [sys.executable, str(SCRIPT), "--repo", str(repo or self.repo.root), *args],
            env=env or git_environment(self.repo.env), capture_output=True, text=True,
            timeout=self_test_hang.HANG_CEILING_SECONDS)

    def survey(self, *extra, tasks=None):
        args = list(extra)
        env = git_environment(self.repo.env)
        if tasks is None:
            args.append("--offline")
        else:
            self.tasks.write_text(json.dumps(tasks))
            env["FAKE_ORBIT_TASKS"] = str(self.tasks)
            args += ["--orbit-bin", str(self.orbit)]
        result = self.run_cli(*args, env=env)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout

    def refused_survey(self):
        result = self.run_cli("--offline", "--json")
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertNotIn("bump", result.stdout)
        return result.stderr

    def report(self, *extra, tasks=None):
        return json.loads(self.survey("--json", *extra, tasks=tasks))

    def signals(self, report):
        """The report's (task, signal, detail) tuples as a multiset: a repeated signal counts twice."""
        return Counter((s["task"], s["signal"], s["detail"]) for s in report["signals"])

    @contextlib.contextmanager
    def case(self, name):
        """One table row: a labelled subTest over its own fresh fixture repository."""
        with self.subTest(case=name):
            self.repo = FixtureRepo(Path(self.tmp.name) / f"case-{next(self.case_ids)}")
            yield

    def tools(self, **schemas):
        """The committed catalog with `schemas` replacing keys of `orbit_task_show`."""
        tools = self.repo.mcp()
        tools[0].update(schemas)
        return tools

    def commit_tools(self, tools, subject="chore: prepare baseline"):
        self.repo.write_mcp(tools)
        self.repo.commit(subject)

    def release(self, tools=None):
        """Tag the baseline release at HEAD, after committing `tools` if given."""
        if tools is not None:
            self.commit_tools(tools)
        self.repo.git("tag", "-f", "v0.35.0")

    def report_change(self, before, after, surface="inputSchema"):
        """Release `orbit_task_show` as `before`, commit `after` under ORB-54 and survey.

        `surface` names the schema the two values replace; None means they are
        {surface: schema} maps.
        """
        self.release(self.tools(**({surface: before} if surface else before)))
        self.commit_tools(self.tools(**({surface: after} if surface else after)),
                          "feat: change contract [ORB-54]")
        return self.report()

    def assert_bump(self, report, bump):
        next_version = {"minor": "0.36.0", "patch": "0.35.1"}[bump]
        self.assertEqual((report["bump"], report["next_version"]), (bump, next_version), report)

    def assert_decision(self, report, *details, task="ORB-54"):
        """No details: a patch with no signals. Otherwise minor with exactly these, each once."""
        expected = Counter((task, "mcp-schema", f"`orbit_task_show` {detail}") for detail in details)
        self.assertEqual(self.signals(report), expected, report)
        self.assert_bump(report, "minor" if details else "patch")

    def check_rows(self, rows, surface="inputSchema"):
        """Run (name, before, after, *details) rows through report_change."""
        for name, before, after, *details in rows:
            with self.case(name):
                self.assert_decision(self.report_change(before, after, surface), *details)

    def add_envelope_fields(self, additions):
        self.repo.replace(TYPES, TAGS_FIELD, TAGS_FIELD + additions)

    def report_release(self, subject, base="v0.35.0", tag="v0.35.1"):
        """Commit the pending edits, tag them and survey `base..tag`."""
        self.repo.commit(subject)
        self.repo.git("tag", tag)
        return self.report("--range", f"{base}..{tag}")

    def assert_envelope_fields(self, report, task, *fields):
        self.assertEqual(self.signals(report), Counter(
            (task, "persisted-field",
             f"field `{field}` added to deny_unknown_fields type `TaskEnvelopeV2`")
            for field in fields))
        self.assert_bump(report, "minor" if fields else "patch")

    def test_a_repeated_signal_fails_the_shared_assertions(self):
        # A real report with one valid signal passes; the same report with that
        # signal repeated must fail rather than match the single expected signal.
        report = self.report_change(schema(), schema(allOf=[required("view")]))
        detail = "property `inputSchema.view` newly required"
        self.assert_decision(report, detail)
        with self.assertRaises(AssertionError):
            self.assert_decision({**report, "signals": report["signals"] * 2}, detail)

    def test_malformed_tool_entries_stop_survey_with_snapshot_diagnostic(self):
        for entry in ("x", {}, {"name": 3}):
            with self.subTest(entry=entry):
                self.repo.git("reset", "--hard", "v0.35.0")
                self.commit_tools([entry], "chore: malformed tool fixture")
                error = self.refused_survey()
                self.assertIn(MCP, error)
                self.assertIn("tool entry 0", error)
                self.assertNotIn("Traceback", error)

    def test_three_dot_range_is_refused_and_names_the_two_dot_form(self):
        result = self.run_cli("--offline", "--range", "v0.35.0...HEAD")
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("A..B", result.stderr)
        self.assertNotIn(".HEAD", result.stderr)

    def test_public_entrypoint_ignores_git_location_environment(self):
        sentinel = Path(self.tmp.name) / "sentinel"
        sentinel.mkdir()
        sentinel_env = git_environment(os.environ)
        sentinel_env.update(
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_CONFIG_NOSYSTEM="1",
            GIT_AUTHOR_NAME="sentinel",
            GIT_AUTHOR_EMAIL="sentinel@example.invalid",
            GIT_COMMITTER_NAME="sentinel",
            GIT_COMMITTER_EMAIL="sentinel@example.invalid",
        )

        def sentinel_git(*args):
            return subprocess.run(
                ["git", "-C", str(sentinel), *GIT_FOREGROUND_MAINTENANCE_ARGS, *args],
                env=sentinel_env,
                capture_output=True, text=True, check=True,
                timeout=self_test_hang.HANG_CEILING_SECONDS)

        sentinel_git("init", "-q", "-b", "sentinel-main")
        (sentinel / "sentinel.txt").write_text("keep this repository unchanged\n")
        sentinel_git("add", "sentinel.txt")
        sentinel_git("commit", "-q", "-m", "sentinel baseline")
        sentinel_git("tag", "sentinel-tag")

        def sentinel_snapshot():
            return {
                "objects": {str(p.relative_to(sentinel / ".git/objects")): p.read_bytes()
                            for p in (sentinel / ".git/objects").rglob("*") if p.is_file()},
                "head_file": (sentinel / ".git/HEAD").read_bytes(),
                "head_commit": sentinel_git("rev-parse", "HEAD").stdout,
                "index": (sentinel / ".git/index").read_bytes(),
                "tags": sentinel_git(
                    "for-each-ref", "--format=%(refname):%(objectname)", "refs/tags").stdout,
                "status": sentinel_git("status", "--porcelain=v1").stdout,
                "file": (sentinel / "sentinel.txt").read_bytes(),
            }

        before = sentinel_snapshot()
        child_env = git_environment(os.environ)
        child_env.update(
            GIT_DIR=str(sentinel / ".git"),
            GIT_WORK_TREE=str(sentinel),
            GIT_INDEX_FILE=str(sentinel / ".git/index"),
            GIT_OBJECT_DIRECTORY=str(sentinel / ".git/objects"),
            GIT_ALTERNATE_OBJECT_DIRECTORIES=str(sentinel / ".git/objects"),
        )
        result = subprocess.run(
            [sys.executable, str(Path(__file__).resolve()),
             "ReleaseBreakingChangesTest.test_schema_bump_and_deny_unknown_field_decide_minor"],
            env=child_env, capture_output=True, text=True,
            timeout=self_test_hang.HANG_CEILING_SECONDS)

        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(sentinel_snapshot(), before,
                         "the public test entrypoint changed the exported sentinel Git repository")

    def test_mcp_schema_bounded_soundness_oracle(self):
        # One real CLI survey batches independent tools so the bounded search
        # adds no subprocess per pair. The validator shares no detector code.
        before_tools, after_tools, witnesses = [], [], {}
        for index, (before, after) in enumerate(bounded_schema_pairs()):
            rejected = [value for value in INSTANCES
                        if schema_accepts_instance(before, value)
                        and not schema_accepts_instance(after, value)]
            for surface in ("inputSchema", "outputSchema"):
                name = f"oracle_{index}_{surface}"
                before_tools.append({"name": name, surface: before})
                after_tools.append({"name": name, surface: after})
                if rejected:
                    witnesses[name] = (before, after, rejected[0])
        self.release(before_tools)
        self.commit_tools(after_tools, "chore: survey bounded schema oracle [ORB-91]")
        report = self.report()
        signaled = {signal["detail"].split("`", 2)[1] for signal in report["signals"]
                    if signal["signal"] == "mcp-schema"}
        missed = {name: case for name, case in witnesses.items() if name not in signaled}
        self.assertEqual(len(missed), 0, f"{len(missed)} unsound schema pairs; "
                         f"first counterexamples (old, new, instance): {list(missed.items())[:10]}")

    def test_same_keyword_conjunct_edits_report_breaking(self):
        def choice(keyword, *types):
            return {keyword: typed(*types)}

        def both(first, second):
            return {"allOf": [first, second]}

        kept = choice("anyOf", "integer", "null")
        cases = [
            (both(kept, choice("anyOf", "string", "integer")),
             both(kept, choice("anyOf", "string", "null"))),
            (both(kept, choice("anyOf", "boolean", "integer")),
             both(kept, choice("anyOf", "string", "boolean"))),
            (both(choice("anyOf", "null"), choice("anyOf", "string", "null")),
             both(choice("anyOf", "integer"), choice("anyOf", "string", "null"))),
            (both(choice("oneOf", "integer"), choice("oneOf", "string", "integer")),
             both(choice("oneOf", "boolean"), choice("oneOf", "string", "integer"))),
            ({"allOf": [choice("anyOf", "string", "boolean"), choice("oneOf", "string", "boolean"),
                        choice("anyOf", "boolean", "null")]}, choice("anyOf", "string", "null")),
        ]
        for index, (before, after) in enumerate(cases):
            with self.case(index):
                report = self.report_change(before, after)
                self.assert_bump(report, "minor")
                self.assertTrue(any(s["signal"] == "mcp-schema" for s in report["signals"]))

    def test_schema_oracle_unknown_keyword_refusal_and_semantics(self):
        with self.assertRaises(ValueError):
            schema_accepts_instance({"items": STRING}, ["a"])
        # Unsupported keywords are refused wherever they sit, even when instance
        # evaluation never visits the subtree.
        skipped_subtrees = [
            ({"allOf": [False, {"items": {}}]}, []),
            ({"if": False, "then": {"items": {}}}, []),
            ({"if": True, "else": {"items": {}}}, []),
            ({"if": {"items": {}}}, []),
            ({"propertyNames": {"items": {}}}, {}),
            ({"anyOf": [True, {"items": {}}]}, []),
            ({"properties": {"a": {"items": {}}}}, {}),
            ({"additionalProperties": {"items": {}}}, {}),
        ]
        for unsupported, instance in skipped_subtrees:
            with self.subTest(schema=unsupported):
                with self.assertRaises(ValueError):
                    schema_accepts_instance(unsupported, instance)
        # Valid unchosen branches stay inactive; keywords inside literal
        # const/enum values and property names are data, not schema. then/else
        # without if have no effect in JSON Schema.
        branches = {"if": required("a"), "then": required("b"), "else": required("c")}
        verdicts = [
            ({"if": False, "then": False, "else": True}, 1, True),
            ({"if": True, "then": False, "else": True}, 1, False),
            ({"const": {"items": {}}, "enum": [{"items": {}}]}, {"items": {}}, True),
            ({"properties": {"items": STRING}}, {"items": "a"}, True),
            ({"then": STRING}, 1, True),
            (branches, {"a": 1}, False),
            (branches, {"c": 1}, True),
            ({"allOf": [{"type": "object"}, {"propertyNames": {"enum": ["a", "b"]}}]},
             {"c": 1}, False),
        ]
        for accepting, instance, accepted in verdicts:
            with self.subTest(schema=accepting, instance=instance):
                self.assertIs(schema_accepts_instance(accepting, instance), accepted)

    def test_schema_bump_and_deny_unknown_field_decide_minor(self):
        # The v0.35.0..v0.36.0 shape: a SQLite migration and a new optional
        # field on the persisted task envelope, next to an additive MCP field.
        self.repo.replace(SCHEMA, "= 67;", "= 68;")
        self.repo.commit("feat: Count-based windows [ORB-19199] (#6539)")
        self.add_envelope_fields(
            "    #[serde(default, skip_serializing_if = \"Option::is_none\")]\n"
            "    pub not_before: Option<String>,\n")
        tools = self.repo.mcp()
        tools[0]["inputSchema"]["properties"]["not_before"] = STRING
        self.commit_tools(
            tools, "feat: Scheduled tasks, core: a `not_before` task field [ORB-19214] (#6544)")
        self.repo.write("docs/notes.md", "notes\n")
        self.repo.commit("docs: notes [ORB-19215] (#6545)")
        self.repo.git("tag", "v0.36.0")

        report = self.report("--range", "v0.35.0..v0.36.0")
        self.assert_bump(report, "minor")
        self.assertEqual(self.signals(report), Counter([
            ("ORB-19199", "schema-version", "SUPPORTED_SCHEMA_VERSION 67 → 68"),
            ("ORB-19214", "persisted-field",
             "field `not_before` added to deny_unknown_fields type `TaskEnvelopeV2`"),
        ]))
        self.assertEqual(report["detected_untagged"], ["ORB-19199", "ORB-19214"])
        self.assertEqual(report["task_source"], "commit-subjects")
        text = self.survey("--range", "v0.35.0..v0.36.0")
        self.assertIn("Bump: minor → 0.36.0", text)
        self.assertIn("ORB-19214 [detected, untagged]", text)

    def test_schema_version_in_host_ledger_and_move(self):
        self.repo.remove(SCHEMA)
        self.repo.write(SCHEMA_STATUS, "pub const SUPPORTED_SCHEMA_VERSION: u32 = 67;\n")
        self.repo.commit("refactor: move schema version")
        self.repo.replace(SCHEMA_STATUS, "= 67;", "= 68;")
        self.repo.commit("feat: migration [ORB-20]")
        self.repo.replace(SCHEMA_STATUS, "= 68;", "= 69;")
        self.repo.commit("feat: another migration [ORB-21]")
        report = self.report()
        self.assertEqual(self.signals(report), Counter([
            ("ORB-20", "schema-version", "SUPPORTED_SCHEMA_VERSION 67 → 68"),
            ("ORB-21", "schema-version", "SUPPORTED_SCHEMA_VERSION 68 → 69"),
        ]))
        self.assertTrue(all(s["file"] == SCHEMA_STATUS for s in report["signals"]))

    def test_same_named_types_in_distinct_files_keep_their_fields_separate(self):
        first = "crates/orbit-types/src/task/first.rs"
        second = "crates/orbit-types/src/task/second.rs"
        source = "#[serde(deny_unknown_fields)]\npub struct Entry {\n    pub id: String,\n%s}\n"
        extra = "    pub extra: String,\n"
        self.repo.write(first, source % "")
        self.repo.write(second, source % extra)
        self.repo.commit("fixture: two module-local records")
        self.repo.write(first, source % extra)
        self.repo.write(second, source % (extra + "    #[serde(skip)]\n    pub local: String,\n"))
        self.repo.commit("feat: add persisted field [ORB-2]")
        report = self.report()
        signals = [row for row in report["signals"] if row["signal"] == "persisted-field"]
        self.assertEqual(len(signals), 1, signals)
        self.assertEqual(signals[0]["file"], first)
        self.assertEqual(signals[0]["detail"], "field `extra` added to deny_unknown_fields type `Entry`")
        self.assertEqual(report["bump"], "minor")

    def test_persisted_field_attributes_decide_by_serde_skip(self):
        rows = (
            ("unconditionally_skipped_fields_do_not_decide_minor",
             "    #[serde(skip)]\n"
             "    pub local_cache: Option<String>,\n"
             "    #[serde(skip_serializing)]\n"
             "    pub transient_state: Option<String>,\n",
             "feat: Add local task state [ORB-52] (#1)", "ORB-52", ()),
            ("same_line_skipped_fields_do_not_decide_minor",
             '    #[doc = "local only"] #[serde(skip)]\n'
             "    pub local_cache: Option<String>,\n"
             '    #[doc = "transient only"] #[serde(skip_serializing)]\n'
             "    pub transient_state: Option<String>,\n",
             "feat: Add local task state on shared lines [ORB-52] (#1)", "ORB-52", ()),
            ("quoted_serde_examples_do_not_hide_persisted_fields",
             '    #[doc = "Persisted field; unlike #[serde(skip)], it is on disk."]\n'
             "    pub documented_skip: Option<String>,\n"
             '    #[doc = "Persisted field; unlike #[serde(skip_serializing)], it is on disk."]\n'
             "    pub documented_skip_serializing: Option<String>,\n"
             '    #[serde(rename = "#[serde(skip)]")]\n'
             "    pub renamed_example: Option<String>,\n",
             "feat: Add persisted task envelope fields [ORB-2]", "ORB-2",
             ("documented_skip", "documented_skip_serializing", "renamed_example")),
        )
        for name, additions, subject, task, fields in rows:
            with self.case(name):
                self.add_envelope_fields(additions)
                self.assert_envelope_fields(self.report_release(subject), task, *fields)

    def test_deny_unknown_types_handles_comment_braces_block_comments_inline_attrs_and_raw_strings(self):
        # Braces in comments/doc strings must not close the struct body early;
        # fields sharing a line with an attribute must be kept (unless skipped);
        # raw strings inside #[serde(...)] must not hide persisted fields; and
        # block-commented #[serde(deny_unknown_fields)] must not classify a type.
        additions = (
            "    // } unmatched brace in line comment\n"
            "    /* } unmatched brace in block comment */\n"
            '    #[doc = "} brace in doc string"]\n'
            "    pub after_comment_braces: Option<String>,\n"
            "    #[serde(default)] pub inline_attr_field: Option<String>,\n"
            "    #[serde(skip)] pub inline_skipped_field: Option<String>,\n"
            '    #[serde(rename = r#"foo), skip"#)]\n'
            "    pub raw_string_rename_field: Option<String>,\n"
        )
        block_commented = (
            "\n/* #[serde(deny_unknown_fields)] */\n"
            "pub struct CommentedDeny {\n"
            "    pub first: String,\n"
            "}\n"
        )
        self.repo.write(TYPES, self.repo.read(TYPES) + block_commented)
        self.repo.commit("chore: Add block-commented struct baseline [ORB-4]")
        self.repo.git("tag", "v0.35.1")

        self.add_envelope_fields(additions)
        self.repo.replace(TYPES, "pub struct CommentedDeny {\n    pub first: String,\n",
                          "pub struct CommentedDeny {\n    pub first: String,\n    pub second: String,\n")
        report = self.report_release("feat: Exercise persisted-field scanner edge cases [ORB-5]",
                                     base="v0.35.1", tag="v0.35.2")
        self.assert_envelope_fields(report, "ORB-5", "after_comment_braces", "inline_attr_field",
                                    "raw_string_rename_field")

    def test_rustfmt_normalized_quoted_serde_examples_decide_minor(self):
        self.add_envelope_fields(
            '    #[doc="Persisted field; unlike #[serde(skip)], it is on disk."]\n'
            "    pub documented_skip: Option<String>,\n"
            '    #[doc="Persisted field; unlike #[serde(skip_serializing)], it is on disk."]\n'
            "    pub documented_skip_serializing: Option<String>,\n")
        source = self.repo.root / TYPES
        original = source.read_text()
        formatted = subprocess.run(
            ["rustfmt", "--edition", "2021", str(source)], capture_output=True,
            text=True, timeout=self_test_hang.HANG_CEILING_SECONDS)
        self.assertEqual(formatted.returncode, 0, formatted.stderr)
        normalized = source.read_text()
        self.assertNotEqual(normalized, original, "fixture must require rustfmt normalization")
        self.assertIn(
            '    #[doc = "Persisted field; unlike #[serde(skip)], it is on disk."]', normalized)
        report = self.report_release("feat: Add documented persisted fields [ORB-3]")
        self.assert_envelope_fields(report, "ORB-3", "documented_skip", "documented_skip_serializing")

    def test_additive_changes_decide_patch(self):
        # New optional field on a type without deny_unknown_fields.
        self.repo.replace(TYPES, "pub struct TaskRow {\n    pub id: String,\n",
                          "pub struct TaskRow {\n    pub id: String,\n    pub title: Option<String>,\n")
        # A new deny_unknown_fields type is new surface, not a changed record.
        self.repo.write(TYPES, self.repo.read(TYPES) + textwrap.dedent("""\

            #[serde(deny_unknown_fields)]
            pub struct Schedule {
                pub at: String,
            }
            """))
        self.repo.commit("feat: Optional title on rows [ORB-20] (#1)")
        # MCP: description-only edits and a new optional property.
        tools = self.repo.mcp()
        tools[0]["description"] = "Show one task by ID."
        tools[0]["inputSchema"]["properties"]["id"]["description"] = "The task's ID"
        tools[1]["inputSchema"]["properties"]["status"] = STRING
        self.commit_tools(tools, "feat: Filter task list by status [ORB-21] (#2)")
        # A new command, a new flag and a new possible value.
        self.repo.replace(f"{GOLDENS}/task.txt", "  list  List tasks\n",
                          "  list  List tasks\n  lint  Lint tasks\n")
        self.repo.write(f"{GOLDENS}/task/lint.txt",
                        "Lint tasks\n\nUsage: orbit task lint [OPTIONS]\n\nOptions:\n"
                        "  -h, --help\n          Print help\n")
        self.repo.replace(f"{GOLDENS}/task/show.txt", "full, compact]", "full, compact, ids]")
        self.repo.replace(f"{GOLDENS}/task/show.txt", "      --pretty\n",
                          "      --wide\n          Wide rows\n\n      --pretty\n")
        self.repo.commit("feat: orbit task lint [ORB-22] (#3)")
        # A new seeded asset and a removed (not added) deprecated key are additive.
        self.repo.write("crates/orbit-core/assets/jobs/new_pipeline.yaml", "id: new\n")
        self.repo.replace(KEYS, '    ("review.before_pr", REVIEW_TIMING_NOTE),\n', "")
        report = self.report_release("feat: New pipeline [ORB-23] (#4)")
        self.assertEqual(report["signals"], [])
        self.assert_bump(report, "patch")
        self.assertEqual(report["changelog_breaking"], [])

    def test_deprecated_key_detection_spans_registry_file_move(self):
        self.repo.git("mv", KEYS, LEGACY_KEYS)
        self.repo.commit("fixture: use the pre-rename registry path")
        self.repo.git("tag", "v0.36.0")
        self.repo.replace(LEGACY_KEYS, "];", '    ("workflow.before_move", "translated"),\n];')
        self.repo.commit("feat: deprecate a key before the move [ORB-49]")
        self.repo.git("mv", LEGACY_KEYS, KEYS)
        self.repo.commit("refactor: move the registry file [ORB-50]")
        self.repo.replace(KEYS, "];", '    ("workflow.after_move", "translated"),\n];')
        self.repo.commit("feat: deprecate a key after the move [ORB-51]")

        self.assertEqual(self.signals(self.report()), Counter([
            ("ORB-49", "deprecated-key", "`workflow.before_move` added to DEPRECATED_CONFIG_KEYS"),
            ("ORB-51", "deprecated-key", "`workflow.after_move` added to DEPRECATED_CONFIG_KEYS"),
        ]))

    def test_conditional_contract_changes(self):
        self.check_rows((
            ("conditional_then_required_decides_minor",
             conditional(), conditional(then={**THEN, **required("id", "view")}),
             "property `inputSchema[then].view` newly required"),
            ("conditional_else_required_decides_minor",
             conditional(), conditional(otherwise=("id", "view")),
             "property `inputSchema[else].view` newly required"),
            # `id` was required of every request at the root; now only the else
            # branch requires it, so every former request still validates.
            ("moving_root_required_into_existing_else_decides_patch",
             conditional(), conditional(required=[])),
            ("conditional_property_names_enum_drop_decides_minor",
             conditional(),
             conditional(then={**THEN, "propertyNames": {"enum": ["id", "fields"]}}),
             '`inputSchema{allOf0}[then][propertyNames]` enum value "view" removed'),
            ("conditional_then_property_removal_decides_minor",
             conditional(), conditional(then={**THEN, "properties": {}}),
             "property `inputSchema{allOf0}[then].view` removed or renamed"),
            ("conditional_additive_changes_decide_patch",
             conditional(),
             conditional(when=("fields", "view"), then={
                 **THEN, "required": [],
                 "propertyNames": {"enum": ["id", "view", "fields", "limit"]}})),
            # Requests that left `then` land in `else`, which asks only for the
            # root-required `id`, so nothing previously valid is rejected.
            ("conditional_selector_only_edit_into_looser_else_stays_patch",
             conditional(), conditional(when=("fields", "view"))),
            # `{id, request_id, view}` was valid; with `crew` also selecting the
            # `then` branch it now falls into `else` and lacks `complexity`.
            ("conditional_if_edit_into_stricter_else_decides_minor",
             guarded(), guarded(when=("request_id", "crew")),
             f"{SELECTOR_INTO_ELSE} and now requires `complexity`"),
            # Dropping the selector name sends requests without `request_id` to
            # `then`, which demands `view`.
            ("conditional_if_edit_into_stricter_then_decides_minor",
             guarded(), guarded(when=()),
             "`inputSchema{allOf0}` conditional `if` edited: instances it moves into "
             "`then` meet a stricter branch and now requires `view`"),
            ("adding_conditional_contract_decides_minor",
             schema(), guarded(), "`inputSchema` conditional constraint added"),
        ))

    def test_conditional_nested_payload_changes(self):
        # Each row's selector narrows from `a` to `a` and `c`, moving requests
        # from the `then` payload schema to the `else` one.
        rows = (
            # `{a, payload: {}}` was valid; its payload now lacks `b`.
            ("conditional_if_edit_into_nested_required_else_decides_minor",
             {}, required("b"), SELECTOR_INTO_ELSE),
            ("conditional_if_edit_between_equal_nested_requirements_stays_patch",
             required("b"), required("b")),
            # Requests leave `then`, which requires payload `b` and `d`, and
            # land in `else`, which requires only `b`.
            ("conditional_if_edit_into_weaker_nested_required_else_stays_patch",
             required("b", "d"), required("b")),
            # `{a, payload: {b}}` was valid under `then`; its payload now lacks `d`.
            ("conditional_if_edit_into_stricter_nested_required_else_decides_minor",
             required("b"), required("b", "d"), SELECTOR_INTO_ELSE),
            # A payload equal to `{required: [b, d]}` passed `then`; `else`'s
            # const object is `{required: [b]}`: literal equality rejects it.
            ("conditional_if_edit_into_const_literal_else_decides_minor",
             {"const": required("b", "d")}, {"const": required("b")}, SELECTOR_INTO_ELSE),
            # Same shape as the const case, with the object as one enum member.
            ("conditional_if_edit_into_enum_literal_else_decides_minor",
             {"enum": [required("b", "d")]}, {"enum": [required("b")]}, SELECTOR_INTO_ELSE),
            # `[{b, d}, {b}]` matched `then`'s `contains` on one item only. In
            # `else`, the weaker `contains` matches both and breaks `maxContains: 1`.
            ("conditional_if_edit_into_max_contains_branch_decides_minor",
             {"type": "array", "contains": required("b", "d"), "maxContains": 1},
             {"type": "array", "contains": required("b"), "maxContains": 1}, SELECTOR_INTO_ELSE),
        )
        self.check_rows([(name, payload_arms(then, other), payload_arms(then, other, ("a", "c")),
                          *details) for name, then, other, *details in rows])
        self.check_rows((
            ("added_then_repeating_enclosing_nested_requirement_stays_patch",
             payload_then(), payload_then(["b"])),
            ("added_then_with_new_nested_requirement_decides_minor",
             payload_then(), payload_then(["c"]),
             "`inputSchema{allOf0}` conditional `then` branch added"),
        ))

    def test_sibling_conditional_changes(self):
        hoisted = {"properties": {"id": STRING, "view": STRING, "fields": {"type": "array"}}}
        both = required("id", "view")
        when_fields = required("fields")
        self.check_rows((
            ("allof_reorder_and_moving_shared_branch_requirement_to_root_stay_patch",
             {"type": "object", "allOf": [{"if": when_fields, "then": both, "else": both}, hoisted]},
             {"type": "object", **both,
              "allOf": [hoisted, {"if": when_fields, "then": {}, "else": {}}]}),
            # `{"b": 0}` was valid; the second arm is selected by `b` alone, so
            # the first arm's selector on `a` guarantees nothing there.
            ("sibling_selector_does_not_guarantee_edited_then_requirement",
             siblings({}, {}), siblings({}, required("a")),
             "property `inputSchema[then].a` newly required"),
            # The first arm's `false` only rejects requests carrying `a`;
            # `{"b": 0}` was valid and now lacks `c`.
            ("false_sibling_then_does_not_mask_edited_then_requirement",
             siblings(False, {}), siblings(False, required("c")),
             "property `inputSchema[then].c` newly required"),
            ("reordering_arms_around_a_false_then_stays_patch",
             siblings(False, {}), siblings(False, {}, reverse=True)),
            ("reordered_siblings_with_own_selector_requirement_stay_patch",
             siblings({}, {}), siblings({}, required("b"), reverse=True)),
        ))

    def test_unreachable_literal_conditional_arms_stay_patch_and_reachable_decide_minor(self):
        # Changes inside `then` under `if: false` or `else` under `if: true`
        # (including alongside another allOf conditional sharing `[then]`/`[else]`)
        # cannot reject any input and must stay patch with no MCP signal. The
        # same edit in a reachable arm, or exposing the arm, rejects `{}`.
        def arm(selector, keyword, body):
            return {"if": selector, keyword: body}

        def beside(selector, keyword, body):
            return {"allOf": [arm(selector, keyword, body), arm(required("x"), keyword, {})]}

        needs_a = required("a")
        value_type = {"type": "object", "required": ["value"], "properties": {"value": STRING}}
        rows = [
            ("false-then-required", arm(False, "then", {}), arm(False, "then", needs_a), {}),
            ("false-then-type", arm(False, "then", {}), arm(False, "then", STRING), {}),
            ("false-then-false", arm(False, "then", STRING), arm(False, "then", False), {}),
            ("true-else-required", arm(True, "else", {}), arm(True, "else", needs_a), {}),
            ("empty-if-else-required", arm({}, "else", {}), arm({}, "else", needs_a), {}),
            ("allof-sibling-false-then-required",
             beside(False, "then", {}), beside(False, "then", needs_a), {}),
            ("allof-sibling-true-else-required",
             beside(True, "else", {}), beside(True, "else", needs_a), {}),
            ("false-else-required", arm(False, "else", {}), arm(False, "else", needs_a), {},
             "property `inputSchema[else].a` newly required"),
            ("true-then-required", arm(True, "then", {}), arm(True, "then", needs_a), {},
             "property `inputSchema[then].a` newly required"),
            ("false-to-true-exposes-then-required",
             arm(False, "then", needs_a), arm(True, "then", needs_a), {},
             "`inputSchema` conditional `if` edited: "
             "instances it moves into `then` meet a stricter branch and now requires `a`"),
            ("property_tightened_to_false_decides_minor",
             value_type, {**value_type, "properties": {"value": False}},
             {"value": "previously valid"}, "`inputSchema.value` schema tightened to false"),
        ]
        for name, before, after, witness, *details in rows:
            with self.case(name):
                self.assertTrue(schema_accepts_instance(before, witness))
                self.assertIs(schema_accepts_instance(after, witness), not details)
                self.assert_decision(self.report_change(before, after), *details)

    def test_oneof_and_anyof_alternative_changes(self):
        view, mode, fields = required("view"), required("mode"), required("fields")
        overlaps = "oneOf alternative overlaps an existing alternative"
        view_branch = {"properties": {"view": STRING}, **view}
        mode_branch = {"properties": {"mode": STRING}, **mode}

        def value(*branches):
            return schema(type="object", properties={"value": {"oneOf": list(branches)}})

        def mode_is(name):
            return {"type": "object", "properties": {"mode": {"type": "string", "enum": [name]}},
                    **mode}

        def valued(constraint, **keywords):
            return {"type": "object", "properties": {"value": constraint}, **keywords}

        def props(*names, **keywords):
            return {"properties": {name: STRING for name in names}, **keywords}

        rows = [
            # An inserted anyOf branch only admits input.
            ("front_inserted_anyof_alternative_is_additive",
             schema(anyOf=[view, mode]), schema(anyOf=[fields, view, mode])),
            # oneOf demands exactly one match: {"view", "fields"} matched only
            # required(view) before, and matches required(fields) too after.
            ("front_inserted_overlapping_oneof_alternative_decides_minor",
             schema(oneOf=[view, mode]), schema(oneOf=[fields, view, mode]),
             f"`inputSchema{{oneOf0}}` {overlaps}"),
            # The new branch requires mode=compact while the old one requires
            # mode=full: no instance matches both.
            ("disjoint_inserted_oneof_alternative_is_additive",
             schema(oneOf=[mode_is("full")]),
             schema(oneOf=[mode_is("full"), mode_is("compact")])),
            ("type_disjoint_const_oneof_alternative_is_additive: new const",
             value(STRING), value(STRING, {"const": 42})),
            ("type_disjoint_const_oneof_alternative_is_additive: new string",
             value({"const": 42}), value(STRING, {"const": 42})),
            # Widening one outer oneOf branch can steal the unique match from
            # the other branch; a sole inner applicator leaves it accepting all.
            *((f"relaxing_branch_inside_outer_oneof_decides_minor {delete}",
               {**with_properties(mode=STRING),
                "oneOf": [{"anyOf": [view], "oneOf": [mode]}, fields]},
               {**with_properties(mode=STRING),
                "oneOf": [{kept: [view if kept == "anyOf" else mode]}, fields]},
               f"`inputSchema{{oneOf0}}{{{delete}0}}` {delete} alternative removed")
              for delete, kept in (("oneOf", "anyOf"), ("anyOf", "oneOf"))),
            *((f"removing_only_inner_applicator_inside_outer_oneof_decides_minor {delete}",
               {**with_properties(mode=STRING), "oneOf": [{delete: [mode]}, fields]},
               {**with_properties(mode=STRING), "oneOf": [{}, fields]},
               f"`inputSchema{{oneOf0}}{{{delete}0}}` {delete} alternative removed")
              for delete in ("oneOf", "anyOf")),
            # Deleting a whole keyword relaxes the schema when the sibling
            # keyword still constrains the same location.
            *((f"removing_whole_applicator_with_surviving_sibling_is_additive: keep {keep}",
               schema(anyOf=[view], oneOf=[mode]),
               schema(**{keep: [view if keep == "anyOf" else mode]}))
              for keep in ("anyOf", "oneOf")),
            ("removing_nested_input_mcp_applicator_is_additive",
             with_properties(options=props("view", type="object", anyOf=[view])),
             with_properties(options=props("view", type="object"))),
            ("replacing_input_mcp_applicator_still_reports_removed_branches",
             {**with_properties(mode=STRING), "anyOf": [view, mode]},
             {**with_properties(mode=STRING), "oneOf": [view, mode]},
             "`inputSchema{anyOf0}` anyOf alternative removed",
             "`inputSchema{anyOf1}` anyOf alternative removed"),
        ]
        # The inserted branch overlaps under JSON Schema instance semantics.
        overlapping = (
            ("integer is a number",
             valued({"type": "integer"}, **required("value")),
             valued({"type": "number"}, **required("value"))),
            ("const matching an integer type still overlaps",
             valued({"type": "integer"}, **required("value")),
             valued({"const": 42}, **required("value"))),
            ("integral numeric const matches an existing number type",
             valued({"const": 42.0}, **required("value")),
             valued({"type": "number"}, **required("value"))),
            ("JSON numeric enum values compare mathematically",
             valued({"enum": [1]}, **required("value")),
             valued({"enum": [1.0]}, **required("value"))),
            ("JSON numeric const values compare mathematically",
             valued({"const": 1}, **required("value")),
             valued({"const": 1.0}, **required("value"))),
            ("optional conflicting property can be omitted",
             valued(STRING), valued({"type": "number"})),
            ("object keywords do not constrain scalar instances",
             {"properties": {}, "additionalProperties": False}, required("value")),
            ("patternProperties can admit a required property",
             {"type": "object", "properties": {}, "patternProperties": {"^value$": STRING},
              "additionalProperties": False},
             {"type": "object", **required("value")}),
        )
        rows += [(f"oneof_overlap_check_respects_json_schema_instance_semantics: {label}",
                  schema(oneOf=[old]), schema(oneOf=[old, new]),
                  f"`inputSchema{{oneOf1}}` {overlaps}") for label, old, new in overlapping]
        unchanged = props("a")
        # Each edited branch keeps no required name and changes its shape, so
        # exact, required-name and same-shape pairing all miss it. The property
        # names it still shares with its old branch pair them.
        shared_name_edits = (
            # Optional `c` removed from the edited branch.
            ("drop c", props("b", "c"), props("b"), [("c", "removed or renamed")]),
            # Required `b` removed and `c` made required in the edited branch.
            ("swap b for c", props("b", "c", **required("b")), props("c", **required("c")),
             [("b", "removed or renamed"), ("c", "newly required")]),
        )
        # Edits whose old and new branches share no property name at all.
        zero_shared_edits = (
            ("zero-shared", props("b", "c"), props("x"),
             [("b", "removed or renamed"), ("c", "removed or renamed")]),
            ("zero-shared required", props("b", **required("b")), props("x", **required("x")),
             [("b", "removed or renamed"), ("x", "newly required")]),
        )
        for keyword in ("anyOf", "oneOf"):
            rows += [
                # Removing the branch that accepted mode-only requests rejects them.
                (f"removed_input_mcp_alternative_decides_minor {keyword}",
                 schema(**{keyword: [view_branch, mode_branch]}),
                 schema(**{keyword: [view_branch]}),
                 f"`inputSchema{{{keyword}1}}` {keyword} alternative removed"),
                # Deleting the constraint also admits {id}-only inputs.
                (f"removing_entire_input_mcp_applicator_is_additive {keyword}",
                 schema(**{keyword: [view]}), schema()),
            ]
            for family, edits, reorderings in (
                    ("edited_mcp_alternative_removals_are_reported",
                     shared_name_edits, (False,)),
                    ("zero_shared_edited_mcp_alternative_changes_are_reported",
                     zero_shared_edits, (False, True))):
                rows += [
                    (f"{family}: {keyword} {label} reordered={reordered}",
                     schema(**{keyword: [unchanged, old]}),
                     schema(**{keyword: [new, unchanged] if reordered else [unchanged, new]}),
                     *(f"property `inputSchema{{{keyword}1}}.{prop}` {change}"
                       for prop, change in changes))
                    for label, old, new, changes in edits for reordered in reorderings]
        # The edited branch moves ahead of the unchanged one. Its old and new
        # positions differ, so each branch's path must be translated on its own.
        old_pair = schema(anyOf=[props("a"), props("b", "c")])
        rows += [
            ("reordered_edited_mcp_alternative_removal_is_reported",
             old_pair, schema(anyOf=[props("b"), props("a")]),
             "property `inputSchema{anyOf1}.c` removed or renamed"),
            ("reordered_tightened_mcp_alternative_reports_required_property",
             old_pair, schema(anyOf=[props("b", "c", **required("c")), props("a")]),
             "property `inputSchema{anyOf1}.c` newly required"),
        ]
        self.check_rows(rows)

        # Output contracts share the comparison, so they get the same signals.
        output = {"type": "object", "properties": {
            "view": STRING, "mode": STRING, "fields": {"type": "array", "items": STRING}}}
        ok = {"type": "object", "properties": {"ok": STRING}}
        self.check_rows((
            ("relaxing_output_branch_inside_outer_oneof_decides_minor",
             {**output, "oneOf": [{"anyOf": [view], "oneOf": [mode]}, fields]},
             {**output, "oneOf": [{"anyOf": [view]}, fields]},
             "`outputSchema{oneOf0}{oneOf0}` oneOf alternative removed"),
            *((f"removed_output_mcp_alternative_decides_minor {keyword}",
               {**ok, keyword: [view_branch, mode_branch]}, {**ok, keyword: [mode_branch]},
               f"`outputSchema{{{keyword}0}}` {keyword} alternative removed")
              for keyword in ("anyOf", "oneOf")),
        ), "outputSchema")

    def test_existing_mcp_alternative_tightening_decides_minor(self):
        overlap = "`inputSchema{oneOf2}` oneOf alternative overlaps an existing alternative"
        for keyword in ("anyOf", "oneOf"):
            with self.case(keyword):
                branches = [required("view"), required("mode")]
                contract = {**with_properties(mode=STRING), keyword: branches}
                self.release(self.tools(inputSchema=contract))
                branches.append(required("fields"))
                self.commit_tools(self.tools(inputSchema=contract), "feat: Append [ORB-56] (#2)")
                # oneOf demands exactly one match, so the appended
                # required(fields) branch steals the single match from
                # {"view", "fields"} inputs.
                appended = [overlap] if keyword == "oneOf" else []
                self.assert_decision(self.report(), *appended, task="ORB-56")

                branches[0]["required"].append("mode")
                self.commit_tools(self.tools(inputSchema=contract), "feat: Tighten [ORB-57] (#3)")
                expected = Counter([("ORB-57", "mcp-schema", "`orbit_task_show` property "
                                     f"`inputSchema{{{keyword}0}}.mode` newly required")])
                expected += Counter(("ORB-56", "mcp-schema", f"`orbit_task_show` {detail}")
                                    for detail in appended)
                report = self.report()
                self.assertEqual(self.signals(report), expected)
                self.assert_bump(report, "minor")

    def test_independent_anyof_member_changes(self):
        # Each allOf member is its own conjunct, so a surviving anyOf at the
        # same instance location is not the deleted sibling's counterpart.
        first = {"anyOf": typed("string", "boolean")}
        second = {"anyOf": typed("string", "integer")}

        def members(*conjuncts):
            return {"allOf": list(conjuncts)}

        pair = members(first, second)
        added = "`inputSchema` anyOf constraint added"
        by_direction = "independent_anyof_sibling_under_allof_decides_by_direction"
        wrapping = "wrapping_bare_anyof_into_allof_with_sibling_decides_minor"
        self.check_rows((
            (f"{by_direction}: drop", pair, members(first)),
            (f"{by_direction}: add", members(first), pair, added),
            ("branch_removed_from_independent_anyof_sibling_decides_minor",
             pair, members(first, {"anyOf": typed("string")}),
             "`inputSchema{allOf1}{anyOf1}` anyOf alternative removed"),
            ("reordering_independent_anyof_members_stays_patch", pair, members(second, first)),
            # Wrapping a bare anyOf into allOf alongside a new independent
            # sibling rejects values the original anyOf accepted.
            (f"{wrapping}: wrapped first", first, pair, added),
            (f"{wrapping}: sibling first", first, members(second, first), added),
            # Unwrapping back to the single bare anyOf relaxes the schema, while
            # unwrapping and dropping an alternative still decides minor.
            (f"{wrapping}: unwrap", members(second, first), first),
            (f"{wrapping}: unwrap and narrow", pair, {"anyOf": typed("boolean")},
             "`inputSchema{allOf0}{anyOf0}` anyOf alternative removed"),
            # Replacing one allOf sibling with a new oneOf must not suppress both.
            (f"{wrapping}: replace with oneOf",
             pair, members(first, {"oneOf": typed("integer")}),
             "`inputSchema{allOf1}{anyOf0}` anyOf alternative removed",
             "`inputSchema{allOf1}{anyOf1}` anyOf alternative removed"),
        ))

    def test_enum_and_type_changes(self):
        def payload(type_):
            return {"type": "object", "properties": {"payload": {"type": type_}}}

        def kind(*values):
            one = {"type": "string", "enum": list(values)}
            return {"type": "object",
                    "properties": {"id": STRING,
                                   "kind": {"anyOf": [one, {"type": "array", "items": one}]}},
                    "required": ["id"]}

        def numeric(level, flag):
            return with_properties(level={"enum": level}, flag={"enum": [flag]})

        def constrained(*when):
            return {"oneOf": [
                {"type": "object", "if": required(*when), "then": required("c")},
                {"type": "object", **required("a")}]}

        def unconstrained(name):
            return {"oneOf": [{"if": required(name), "then": {}}, STRING]}

        def kinds(*branches):
            return {"type": "object", "oneOf": list(branches)}

        def tagged_kind(*values):
            return {"type": "object", **required("kind"),
                    "properties": {"kind": {"enum": list(values)}}}

        enum_a = {"properties": {"kind": {"enum": ["a"]}}, **required("kind")}
        unlisted_kind = {"properties": {"kind": {}}, **required("kind")}
        floats = [1.0, [2.0, {"depth": 3.0}], "full"]
        selector = "conditional_selector_edit_inside_oneof_needs_a_constraining_arm"
        self.check_rows((
            ("anyof_input_enum_widening_is_additive", kind("a", "b"), kind("a", "b", "c")),
            ("anyof_input_enum_narrowing_decides_minor", kind("a", "b"), kind("a"),
             '`inputSchema.kind{anyOf0}` enum value "b" removed',
             '`inputSchema.kind{anyOf1}[items]` enum value "b" removed'),
            ("numeric_enum_representation_change_is_not_a_removal",
             numeric([1, [2, {"depth": 3}], "full"], True), numeric(floats, True)),
            # A real removal and a boolean-to-number change are still breaking.
            ("numeric_enum_representation_change_is_not_a_removal: real removal",
             numeric(floats, True), numeric(floats[1:], 1),
             "`inputSchema.level` enum value 1 removed",
             "`inputSchema.flag` enum value true removed"),
            # With empty `then` and no `else` the branch accepts every instance
            # in both revisions, so moving the selector changes nothing.
            (f"{selector}: unconstrained",
             unconstrained("a"), unconstrained("b")),
            # A constrained arm makes the selector decide which instances are
            # held to it: {"a": 1} matched only the second branch before; once
            # the selector also needs `b` the first accepts it too.
            (f"{selector}: constrained",
             constrained("a"), constrained("a", "b"),
             "`inputSchema{oneOf0}` conditional `if` edited inside oneOf alternative"),
            # {"kind":"b","fields":[]} matches only the second branch before
            # this edit, then both branches after it, so oneOf rejects it.
            ("removing_enum_keyword_inside_oneof_decides_minor",
             kinds(enum_a, required("fields")), kinds(unlisted_kind, required("fields")),
             "`inputSchema{oneOf0}.kind` enum constraint removed inside oneOf alternative"),
            ("removing_root_properties_keyword_stays_additive",
             {"type": "object", **enum_a}, {"type": "object", **required("kind")}),
        ))
        for surface in ("inputSchema", "outputSchema"):
            # Deleting the whole map makes {kind: b} match both branches.
            # Reverse the alternatives too, so surviving branch identity matters.
            self.check_rows((
                (f"removing_properties_keyword_inside_oneof_decides_minor {surface}",
                 kinds(tagged_kind("a"), tagged_kind("b")),
                 kinds(tagged_kind("b"), {"type": "object", **required("kind")}),
                 f"`{surface}{{oneOf0}}` properties constraint removed inside oneOf alternative"),
            ), surface)
        widened = payload(["integer", "number"])
        rewrite = "mcp_output_type_widening_and_equivalent_rewrite"
        self.check_rows((
            (f"{rewrite}: widen", payload("integer"), payload("number"),
             '`outputSchema.payload` type "integer" → "number"'),
            (f"{rewrite}: equivalent", payload("number"), widened),
            ("removing_output_type_alone_decides_minor", {"type": "integer"}, {},
             "`outputSchema` type constraint removed"),
        ), "outputSchema")

        # Rows spanning both surfaces.
        def surfaces(inputs, outputs):
            return {"inputSchema": inputs, "outputSchema": outputs}

        narrowed = with_properties(id={"type": "integer", "description": "Task ID"})
        # Integer 1 matched only the integer branch before; then it matches both.
        relaxed = {"oneOf": [{}, {"type": "integer"}]}
        disjoint = {"oneOf": [STRING, {"type": "integer"}]}
        root = {"type": "object",
                "properties": {"id": STRING, "view": STRING, "mode": STRING,
                               "fields": {"type": "array"}},
                **required("id", "view")}
        loose = {**root, **required("id")}

        def one_of_outputs(*values):
            return {"oneOf": [{"properties": {"kind": {"enum": list(values)}}, **required("kind")},
                              required("fields")]}

        controls = "removing_type_inside_oneof_decides_minor_with_additive_controls"
        relaxations = "oneof_branch_relaxations_decide_minor_but_root_relaxations_stay_patch"
        self.check_rows((
            (f"{rewrite}: narrow input", surfaces(schema(), widened), surfaces(narrowed, widened),
             '`inputSchema.id` type "string" → "integer"'),
            (f"{controls}: removal", surfaces(disjoint, STRING), surfaces(relaxed, {}),
             "`inputSchema{oneOf0}` type constraint removed inside oneOf alternative",
             "`outputSchema` type constraint removed"),
            (f"{controls}: disjoint", surfaces(disjoint, {}),
             surfaces({"oneOf": [{"type": "boolean"}, *disjoint["oneOf"]]}, {})),
            (f"{relaxations}: root",
             surfaces(root, {"type": "string", "enum": ["a"]}),
             surfaces(loose, {"type": "string", "enum": ["a", "b"]})),
            (f"{relaxations}: branch",
             surfaces({**loose, "oneOf": [required("view", "mode"), required("fields")]},
                      one_of_outputs("a")),
             surfaces({**loose, "oneOf": [required("view"), required("fields")]},
                      one_of_outputs("a", "b")),
             "property `inputSchema{oneOf0}.mode` no longer required inside oneOf alternative",
             '`outputSchema{oneOf0}.kind` enum value "b" added inside oneOf alternative'),
            ("removing_root_enum_constraint_stays_additive",
             surfaces({"type": "object"}, {"type": "string", "enum": ["a"]}),
             surfaces({"type": "object"}, STRING)),
        ), None)

    def test_object_constraint_changes(self):
        options = {"type": "object", "properties": {"mode": STRING}}
        strict = {**options, **required("mode")}
        option_required = "property `inputSchema.options.mode` newly required"

        def extra_object(name):
            return {"type": "object", "properties": {name: STRING}, **required(name)}

        open_properties = {"properties": {"a": {}, "b": True, "c": {"description": "free"},
                                          "d": {"properties": {"x": {}}}}}
        children = (STRING, False, {"properties": {"nested": required("x")}})
        closing = "closing_additional_properties_decides_minor_and_reopening_is_additive"
        self.check_rows((
            ("new_properties_on_open_mcp_schema", {}, open_properties),
            *((f"new_properties_on_open_mcp_schema: constrained {child}", {}, {"properties": {"a": child}},
               "`inputSchema` properties constraint added") for child in children),
            ("required_children_of_new_optional_mcp_object_decide_patch",
             schema(), with_properties(options=strict)),
            ("new_optional_mcp_object_decides_patch", schema(), with_properties(options=options)),
            ("required_field_added_to_existing_mcp_object_decides_minor",
             with_properties(options=options), with_properties(options=strict), option_required),
            ("allof_required_on_existing_mcp_object_decides_minor",
             schema(), schema(allOf=[required("view")]),
             "property `inputSchema.view` newly required"),
            (f"{closing}: close",
             schema(additionalProperties=True), schema(additionalProperties=False),
             "`inputSchema` additionalProperties closed"),
            (f"{closing}: reopen",
             schema(additionalProperties=False), schema()),
            ("new_optional_boolean_property_decides_patch",
             schema(), with_properties(options=True)),
            ("existing_boolean_schema_property_gaining_required_child_decides_minor",
             with_properties(options=True), with_properties(options=strict),
             "`inputSchema.options` properties constraint added",
             "`inputSchema.options` type constraint added", option_required),
            # `false` accepts nothing, so relaxing it to an object that requires
            # a child only admits input.
            ("false_boolean_schema_property_gaining_required_child_decides_patch",
             with_properties(extra=False), with_properties(extra=extra_object("m"))),
            ("false_additional_properties_gaining_required_child_decides_patch",
             schema(additionalProperties=False),
             schema(additionalProperties=extra_object("x"))),
        ))

    def test_unreadable_mcp_baseline_refuses_a_recommendation(self):
        def advance_baseline(write):
            write()
            self.repo.commit("chore: prepare baseline snapshot [ORB-60]")
            self.release()
            return self.repo.git("rev-parse", "HEAD").strip()

        # Controls: an absent path and a valid empty catalog accept a first catalog.
        for label, baseline in (("absent", None), ("empty-array", "[]"),
                                ("empty-tools", '{"tools": []}')):
            with self.subTest(control=label):
                advance_baseline(lambda: self.repo.remove(MCP) if baseline is None
                                 else self.repo.write(MCP, baseline + "\n"))
                self.commit_tools(MCP_TOOLS, "feat: add the first catalog [ORB-61] (#1)")
                report = self.report()
                self.assertEqual(report["signals"], [])
                self.assertEqual(report["bump"], "patch")
        # A readable baseline still reports a removed tool.
        advance_baseline(lambda: self.repo.write_mcp(MCP_TOOLS))
        self.commit_tools(MCP_TOOLS[1:], "feat: drop a tool [ORB-62] (#2)")
        report = self.report()
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(self.signals(report), Counter([
            ("ORB-62", "mcp-schema", f"tool `{MCP_TOOLS[0]['name']}` removed")]))

        def assert_refused(base):
            stderr = self.refused_survey()
            self.assertIn(base, stderr)
            self.assertIn(MCP, stderr)

        # A baseline object without `tools` or with a non-array one is refused.
        for label, baseline in (("no-tools", '{"version": 1}'), ("scalar-tools", '{"tools": 3}'),
                                ("null", "null")):
            with self.subTest(refused=label):
                base = advance_baseline(lambda: self.repo.write(MCP, baseline + "\n"))
                self.commit_tools(MCP_TOOLS[1:], "feat: replace the catalog [ORB-63] (#3)")
                assert_refused(base)

        # A tree that lists the baseline blob but cannot read it is refused too.
        base = advance_baseline(lambda: self.repo.write_mcp(MCP_TOOLS[:1]))
        blob = self.repo.git("rev-parse", f"{base}:{MCP}").strip()
        (self.repo.root / ".git/objects" / blob[:2] / blob[2:]).unlink()
        self.commit_tools(MCP_TOOLS, "feat: grow the catalog [ORB-64] (#4)")
        assert_refused(base)

    def test_help_removal_is_found_when_repo_is_a_subdirectory(self):
        self.repo.write("tools/note.txt", "x\n")
        self.repo.remove(f"{GOLDENS}/task/show.txt")
        self.repo.commit("feat: Remove task show [ORB-55] (#1)")
        result = self.run_cli("--offline", "--json", repo=self.repo.root / "tools")
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertIn(("ORB-55", "cli-help"),
                      {(s["task"], s["signal"]) for s in report["signals"]})

    def test_tag_forces_minor_and_breaking_notes_draft_bullets(self):
        self.repo.write("docs/ship.md", "ship\n")
        self.repo.commit("feat: Retire ship-sweep [ORB-30] (#1)")
        self.repo.replace(LAYOUT, "= 3;", "= 4;")
        self.repo.commit("feat: Move run logs [ORB-31] (#2)")
        self.repo.write("docs/other.md", "other\n")
        self.repo.commit("fix: Unrelated [ORB-32] (#3)")
        tasks = {
            "ORB-30": {"title": "Retire ship-sweep", "tags": ["release", "breaking-change"],
                       "execution_summary": "## Summary\n\nDone.\n\nBreaking: orbit run ship-sweep "
                                            "removed → use orbit run auto drains or orbit run ship\n"},
            "ORB-31": {"title": "Move run logs", "tags": [], "execution_summary": "No note."},
            "ORB-32": {"title": "Unrelated", "tags": [],
                       "execution_summary": "Not breaking: nothing to migrate."},
        }

        report = self.report("--range", "v0.35.0..HEAD", tasks=tasks)
        self.assertEqual(report["task_source"], "orbit")
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["tagged_without_signal"], ["ORB-30"])
        self.assertEqual(report["detected_untagged"], ["ORB-31"])
        self.assertEqual(report["changelog_breaking"][0],
                         "- **Retire ship-sweep**: orbit run ship-sweep removed -> use orbit run "
                         "auto drains or orbit run ship ([ORB-30])")
        placeholder = report["changelog_breaking"][1]
        self.assertTrue(placeholder.startswith("- **Move run logs**: TODO: ORB-31 has no "
                                               "`Breaking:` note"), placeholder)
        self.assertTrue(placeholder.endswith("([ORB-31])"), placeholder)
        self.assertEqual(len(report["changelog_breaking"]), 2)
        # STD-09 §R19: one line per change with an ASCII `->` migration.
        for bullet in report["changelog_breaking"]:
            self.assertNotIn("\n", bullet)
            self.assertIn("->", bullet)
            self.assertNotIn("→", bullet)
        text = self.survey("--range", "v0.35.0..HEAD", tasks=tasks)
        self.assertIn("### Breaking (draft)", text)
        self.assertNotIn("Breaking Changes", text)

        # The tag alone decides minor when nothing is detected.
        only_tag = self.report("--range", "v0.35.0..HEAD~2", tasks=tasks)
        self.assertEqual((only_tag["bump"], only_tag["signals"]), ("minor", []))

        # Unknown to Orbit, a task falls back to its commit subject.
        fallback = self.report("--range", "v0.35.0..HEAD", tasks={})
        self.assertEqual(fallback["task_source"], "commit-subjects")
        self.assertEqual(fallback["detected_untagged"], ["ORB-31"])

    def test_bundle_commits_attribute_every_task_id(self):
        # A bundle's second id lives only in its Orbit-Task trailer (the
        # subject had no room), and an older subject brackets a comma list:
        # each tagged task still reaches the report.
        self.repo.commit("feat: A bundle of two changes [ORB-40] (#5)\n\n"
                         "- ORB-40: first\n- ORB-41: second\n\n"
                         "Orbit-Task: ORB-40\nOrbit-Task: ORB-41")
        self.repo.commit("feat(dashboard): drain card [ORB-42, ORB-43] (#6)")
        tagged = {"tags": ["breaking-change"],
                  "execution_summary": "Breaking: x removed → use y"}
        tasks = {task_id: dict(tagged, title=task_id)
                 for task_id in ("ORB-40", "ORB-41", "ORB-42", "ORB-43")}

        report = self.report("--range", "v0.35.0..HEAD", tasks=tasks)
        self.assertEqual(report["task_source"], "orbit")
        self.assertEqual(report["tasks_unread"], [])
        self.assertEqual(sorted(task["id"] for task in report["breaking"]),
                         ["ORB-40", "ORB-41", "ORB-42", "ORB-43"])
        self.assertEqual(report["tagged_without_signal"],
                         ["ORB-40", "ORB-41", "ORB-42", "ORB-43"])

    def test_squash_body_task_lines_link_tagged_task(self):
        self.repo.commit("Remove old feature (#10)\n\n"
                         "* chore: remove feature [ORB-50]\n\n"
                         "Orbit-Task: ORB-50\n\n"
                         "* review: follow-up\n\n"
                         "Orbit-Task: ORB-50\n"
                         "Orbit-Task: ORB-51 extra text\n\n"
                         "---------\n\nCo-authored-by: Example <x@example.invalid>")
        tasks = {"ORB-50": {"title": "Remove old feature", "tags": ["breaking-change"],
                            "execution_summary": "Breaking: old removed → use new"}}
        report = self.report(tasks=tasks)
        self.assertEqual([task["id"] for task in report["breaking"]], ["ORB-50"])
        self.assertEqual(report["breaking"][0]["commits"],
                         [self.repo.git("rev-parse", "--short=10", "HEAD").strip()])
        self.assertEqual(report["tasks_unread"], [])
        self.assertEqual(report["breaking"][0]["breaking_notes"], ["old removed → use new"])
        self.assertTrue(report["breaking"][0]["tagged"])

    def test_each_mechanical_signal(self):
        # A subcommand's copy of a global option moves to the condensed
        # Global options list: the option still exists at the program root.
        self.repo.replace(f"{GOLDENS}/task/show.txt",
                          "      --format <MODE>\n          Output format\n\n"
                          "          [possible values: auto, json]\n\n", "")
        self.repo.write(f"{GOLDENS}/task/show.txt", self.repo.read(f"{GOLDENS}/task/show.txt")
                        + "\nGlobal options (see 'orbit --help' for descriptions):\n"
                          "  --format <MODE>\n")
        self.repo.commit("feat: condense global options [ORB-39] (#0)")
        self.repo.replace(LAYOUT, "= 3;", "= 4;")
        self.repo.commit("feat: layout [ORB-40] (#1)")
        self.repo.replace(f"{GOLDENS}/task.txt", "  list  List tasks\n", "")
        self.repo.commit("feat: drop task list [ORB-41] (#2)")
        self.repo.replace(f"{GOLDENS}/task/show.txt", "      --pretty\n          Indent the JSON\n\n", "")
        self.repo.commit("feat: drop --pretty [ORB-42] (#3)")
        self.repo.replace(f"{GOLDENS}/task/show.txt", "full, compact]", "full]")
        self.repo.replace(f"{GOLDENS}/root.txt", "          - json:   A single JSON document\n", "")
        self.repo.commit("feat: drop values [ORB-43] (#4)")
        tools = self.repo.mcp()
        del tools[1]
        self.commit_tools(tools, "feat: drop tool [ORB-44] (#5)")
        tools = self.repo.mcp()
        show = tools[0]["inputSchema"]
        del show["properties"]["fields"]
        show["properties"]["view"]["enum"] = ["full"]
        show["properties"]["id"]["type"] = "integer"
        show["properties"]["limit"] = {"type": "integer"}
        show["required"] = ["id", "limit"]
        self.commit_tools(tools, "feat: reshape task show [ORB-45] (#6)")
        self.repo.replace(TYPES, "    Task { id: String },", "    Task { id: String, workspace: String },")
        self.repo.replace(TYPES, "        sha: String,\n", "        sha: String,\n        repo: String,\n")
        self.repo.commit("feat: relation targets [ORB-46] (#7)")
        self.repo.replace(KEYS, "];", '    ("workflow.old_key", "translated"),\n];')
        self.repo.commit("feat: retire a key [ORB-47] (#8)")
        self.repo.remove(ACTIVITY)
        self.repo.commit("feat: retire sweep [ORB-48] (#9)")

        report = self.report()  # default range: the last vX.Y.Z tag..HEAD
        self.assertEqual(report["range"], "v0.35.0..HEAD")
        self.assertEqual(self.signals(report), Counter([
            ("ORB-40", "layout-version", "SUPPORTED_LAYOUT_VERSION 3 → 4"),
            ("ORB-41", "cli-help", "command `orbit task list` removed"),
            ("ORB-42", "cli-help", "flag `orbit task show --pretty` removed"),
            ("ORB-43", "cli-help", "possible value `compact` of `orbit task show --view` removed"),
            ("ORB-43", "cli-help", "possible value `json` of `orbit --format` removed"),
            ("ORB-44", "mcp-schema", "tool `orbit_task_list` removed"),
            ("ORB-45", "mcp-schema",
             "`orbit_task_show` property `inputSchema.fields` removed or renamed"),
            ("ORB-45", "mcp-schema", "`orbit_task_show` `inputSchema.id` type \"string\" → \"integer\""),
            ("ORB-45", "mcp-schema", "`orbit_task_show` `inputSchema.view` enum value \"compact\" removed"),
            ("ORB-45", "mcp-schema", "`orbit_task_show` property `inputSchema.limit` newly required"),
            ("ORB-46", "persisted-field",
             "field `Task.workspace` added to deny_unknown_fields type `RelationTarget`"),
            ("ORB-46", "persisted-field",
             "field `Commit.repo` added to deny_unknown_fields type `RelationTarget`"),
            ("ORB-47", "deprecated-key", "`workflow.old_key` added to DEPRECATED_CONFIG_KEYS"),
            ("ORB-48", "seeded-asset", "seeded asset removed"),
        ]))
        self.assertEqual(report["bump"], "minor")

    def test_one_line_option_rows_keep_the_surface_they_replace(self):
        # The same options and values in the one-line layout are no removal;
        # dropping one from a named value heading still is.
        rows = ("Show a task by ID\n\nUsage: orbit task show [OPTIONS] <ID>\n\n"
                "Arguments:\n  <ID>  Task ID\n\nOptions:\n"
                "      --view <VIEW>    Projection [see \"--view values\"]\n"
                "      --pretty         Indent the JSON\n"
                "      --format <MODE>  Output format [values: auto, json]\n"
                "  -h, --help           Print help\n\n"
                "--view values:\n  full     Every field\n  compact\n")
        self.repo.write(f"{GOLDENS}/task/show.txt", rows)
        self.repo.commit("feat: one-line options [ORB-60] (#1)")
        self.assertEqual(self.signals(self.report()), Counter())
        self.repo.write(f"{GOLDENS}/task/show.txt", rows.replace("  compact\n", ""))
        self.repo.commit("feat: drop a value [ORB-61] (#2)")
        self.assertEqual(self.signals(self.report()), Counter([
            ("ORB-61", "cli-help", "possible value `compact` of `orbit task show --view` removed")]))
        # A comma-separated heading, and values the value name spells.
        more = rows.replace("Options:\n", "Options:\n"
                            "      --kind <KIND>    Kind [see \"--kind values\"]\n"
                            "      --size <s|m|l>   Size\n") + "\n--kind values:\n  one, two,\n  three\n"
        self.repo.write(f"{GOLDENS}/task/show.txt", more)
        self.repo.commit("feat: restore and add values [ORB-62] (#3)")
        self.repo.write(f"{GOLDENS}/task/show.txt",
                        more.replace("two,\n  three", "two").replace("s|m|l", "s|m"))
        self.repo.commit("feat: drop more values [ORB-63] (#4)")
        self.assertEqual(Counter(found for found in self.signals(self.report()).elements()
                                 if found[0] == "ORB-63"), Counter([
            ("ORB-63", "cli-help", "possible value `three` of `orbit task show --kind` removed"),
            ("ORB-63", "cli-help", "possible value `l` of `orbit task show --size` removed")]))


if __name__ == "__main__":
    unittest.main()

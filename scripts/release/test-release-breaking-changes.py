#!/usr/bin/env python3
"""Exercise release-breaking-changes.py over MCP snapshots and fixture repositories.

CLI tests build a throwaway Git repository with miniature copies of the
surfaces the detector reads, commit fixture diffs under `[ORB-N]` subjects and
run the script's CLI over the tagged range. Task tags and execution summaries
come from a stub `orbit` binary that serves a JSON fixture.
"""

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
from release_schema_oracle import INSTANCES, bounded_schema_pairs, schema_accepts_instance

SCRIPT = Path(__file__).resolve().parent / "release-breaking-changes.py"
GIT_LOCATION_ENV = ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_OBJECT_DIRECTORY",
                    "GIT_ALTERNATE_OBJECT_DIRECTORIES", "GIT_COMMON_DIR")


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
        result = subprocess.run(["git", "-C", str(self.root), *args], env=self.env,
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


class ReleaseBreakingChangesTest(unittest.TestCase):
    def setUp(self):
        scratch = SCRIPT.parent.parent / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        self.tmp = tempfile.TemporaryDirectory(prefix="release-breaking-", dir=scratch)
        self.addCleanup(self.tmp.cleanup)
        self.repo = FixtureRepo(Path(self.tmp.name) / "repo")
        self.orbit = Path(self.tmp.name) / "orbit"
        self.orbit.write_text(FAKE_ORBIT)
        self.orbit.chmod(0o755)
        self.tasks = Path(self.tmp.name) / "tasks.json"
        self.tasks.write_text("{}")

    def survey(self, *extra, tasks=None):
        args = [sys.executable, str(SCRIPT), "--repo", str(self.repo.root), *extra]
        env = git_environment(self.repo.env)
        if tasks is None:
            args.append("--offline")
        else:
            self.tasks.write_text(json.dumps(tasks))
            env["FAKE_ORBIT_TASKS"] = str(self.tasks)
            args += ["--orbit-bin", str(self.orbit)]
        result = subprocess.run(args, env=env, capture_output=True, text=True,
                                timeout=self_test_hang.HANG_CEILING_SECONDS)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout

    def refused_survey(self):
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "--repo", str(self.repo.root), "--offline", "--json"],
            env=git_environment(self.repo.env), capture_output=True, text=True,
            timeout=self_test_hang.HANG_CEILING_SECONDS)
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertNotIn("bump", result.stdout)
        return result.stderr

    def report(self, *extra, tasks=None):
        return json.loads(self.survey("--json", *extra, tasks=tasks))

    def signals(self, report):
        return {(s["task"], s["signal"], s["detail"]) for s in report["signals"]}

    def test_malformed_tool_entries_stop_survey_with_snapshot_diagnostic(self):
        for entry in ("x", {}, {"name": 3}):
            with self.subTest(entry=entry):
                self.repo.git("reset", "--hard", "v0.35.0")
                self.repo.write_mcp([entry])
                self.repo.commit("chore: malformed tool fixture")
                error = self.refused_survey()
                self.assertIn(MCP, error)
                self.assertIn("tool entry 0", error)
                self.assertNotIn("Traceback", error)

    def test_three_dot_range_is_refused_and_names_the_two_dot_form(self):
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "--repo", str(self.repo.root),
             "--offline", "--range", "v0.35.0...HEAD"],
            env=git_environment(self.repo.env), capture_output=True, text=True,
            timeout=self_test_hang.HANG_CEILING_SECONDS)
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
                ["git", "-C", str(sentinel), *args], env=sentinel_env,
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
        self.repo.write_mcp(before_tools)
        self.repo.commit("chore: prepare bounded schema oracle [ORB-90]")
        self.repo.git("tag", "-f", "v0.35.0")
        self.repo.write_mcp(after_tools)
        self.repo.commit("chore: survey bounded schema oracle [ORB-91]")
        report = self.report()
        signaled = {signal["detail"].split("`", 2)[1] for signal in report["signals"]
                    if signal["signal"] == "mcp-schema"}
        missed = {name: case for name, case in witnesses.items() if name not in signaled}
        self.assertEqual(len(missed), 0, f"{len(missed)} unsound schema pairs; "
                         f"first counterexamples (old, new, instance): {list(missed.items())[:10]}")

    def test_same_keyword_conjunct_edits_report_breaking(self):
        def choice(keyword, *types):
            return {keyword: [{"type": t} for t in types]}

        cases = [
            ({"allOf": [choice("anyOf", "integer", "null"), choice("anyOf", "string", "integer")]},
             {"allOf": [choice("anyOf", "integer", "null"), choice("anyOf", "string", "null")]}),
            ({"allOf": [choice("anyOf", "integer", "null"), choice("anyOf", "boolean", "integer")]},
             {"allOf": [choice("anyOf", "integer", "null"), choice("anyOf", "string", "boolean")]}),
            ({"allOf": [choice("anyOf", "null"), choice("anyOf", "string", "null")]},
             {"allOf": [choice("anyOf", "integer"), choice("anyOf", "string", "null")]}),
            ({"allOf": [choice("oneOf", "integer"), choice("oneOf", "string", "integer")]},
             {"allOf": [choice("oneOf", "boolean"), choice("oneOf", "string", "integer")]}),
            ({"allOf": [choice("anyOf", "string", "boolean"), choice("oneOf", "string", "boolean"),
                        choice("anyOf", "boolean", "null")]}, choice("anyOf", "string", "null")),
        ]
        for index, (before, after) in enumerate(cases):
            with self.subTest(case=index):
                tools = self.repo.mcp()
                tools[0]["inputSchema"] = before
                self.repo.write_mcp(tools)
                self.repo.commit("chore: prepare conjunct edit [ORB-90]")
                self.repo.git("tag", "-f", "v0.35.0")
                tools[0]["inputSchema"] = after
                self.repo.write_mcp(tools)
                self.repo.commit("chore: edit conjunct [ORB-91]")
                report = self.report()
                self.assertEqual(report["bump"], "minor")
                self.assertTrue(any(s["signal"] == "mcp-schema" for s in report["signals"]))

    def test_schema_oracle_unknown_keyword_refusal_and_semantics(self):
        with self.assertRaises(ValueError):
            schema_accepts_instance({"items": {"type": "string"}}, ["a"])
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
        for schema, instance in skipped_subtrees:
            with self.subTest(schema=schema):
                with self.assertRaises(ValueError):
                    schema_accepts_instance(schema, instance)
        # Valid unchosen branches stay inactive; keywords inside literal
        # const/enum values and property names are data, not schema.
        self.assertTrue(schema_accepts_instance(
            {"if": False, "then": False, "else": True}, 1))
        self.assertFalse(schema_accepts_instance(
            {"if": True, "then": False, "else": True}, 1))
        self.assertTrue(schema_accepts_instance(
            {"const": {"items": {}}, "enum": [{"items": {}}]}, {"items": {}}))
        self.assertTrue(schema_accepts_instance(
            {"properties": {"items": {"type": "string"}}}, {"items": "a"}))
        # then/else without if have no effect in JSON Schema.
        self.assertTrue(schema_accepts_instance({"then": {"type": "string"}}, 1))
        self.assertFalse(schema_accepts_instance(
            {"if": {"required": ["a"]}, "then": {"required": ["b"]}, "else": {"required": ["c"]}},
            {"a": 1},
        ))
        self.assertTrue(schema_accepts_instance(
            {"if": {"required": ["a"]}, "then": {"required": ["b"]}, "else": {"required": ["c"]}},
            {"c": 1},
        ))
        self.assertFalse(schema_accepts_instance(
            {"allOf": [{"type": "object"}, {"propertyNames": {"enum": ["a", "b"]}}]},
            {"c": 1},
        ))

    def test_schema_bump_and_deny_unknown_field_decide_minor(self):
        # The v0.35.0..v0.36.0 shape: a SQLite migration and a new optional
        # field on the persisted task envelope, next to an additive MCP field.
        self.repo.replace(SCHEMA, "= 67;", "= 68;")
        self.repo.commit("feat: Count-based windows [ORB-19199] (#6539)")
        self.repo.replace(TYPES, "    pub tags: Vec<String>,\n",
                          "    pub tags: Vec<String>,\n"
                          "    #[serde(default, skip_serializing_if = \"Option::is_none\")]\n"
                          "    pub not_before: Option<String>,\n")
        tools = self.repo.mcp()
        tools[0]["inputSchema"]["properties"]["not_before"] = {"type": "string"}
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Scheduled tasks, core: a `not_before` task field [ORB-19214] (#6544)")
        self.repo.write("docs/notes.md", "notes\n")
        self.repo.commit("docs: notes [ORB-19215] (#6545)")
        self.repo.git("tag", "v0.36.0")

        report = self.report("--range", "v0.35.0..v0.36.0")
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["next_version"], "0.36.0")
        self.assertEqual(self.signals(report), {
            ("ORB-19199", "schema-version", "SUPPORTED_SCHEMA_VERSION 67 → 68"),
            ("ORB-19214", "persisted-field",
             "field `not_before` added to deny_unknown_fields type `TaskEnvelopeV2`"),
        })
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
        self.assertEqual(self.signals(report), {
            ("ORB-20", "schema-version", "SUPPORTED_SCHEMA_VERSION 67 → 68"),
            ("ORB-21", "schema-version", "SUPPORTED_SCHEMA_VERSION 68 → 69"),
        })
        self.assertTrue(all(s["file"] == SCHEMA_STATUS for s in report["signals"]))

    def test_same_named_types_in_distinct_files_keep_their_fields_separate(self):
        first = "crates/orbit-types/src/task/first.rs"
        second = "crates/orbit-types/src/task/second.rs"
        source = "#[serde(deny_unknown_fields)]\npub struct Entry {\n    pub id: String,\n%s}\n"
        self.repo.write(first, source % "")
        self.repo.write(second, source % "    pub extra: String,\n")
        self.repo.commit("fixture: two module-local records")
        self.repo.write(first, source % "    pub extra: String,\n")
        self.repo.write(second, source % "    pub extra: String,\n    #[serde(skip)]\n    pub local: String,\n")
        self.repo.commit("feat: add persisted field [ORB-2]")
        report = self.report()
        signals = [row for row in report["signals"] if row["signal"] == "persisted-field"]
        self.assertEqual(len(signals), 1, signals)
        self.assertEqual(signals[0]["file"], first)
        self.assertEqual(signals[0]["detail"], "field `extra` added to deny_unknown_fields type `Entry`")
        self.assertEqual(report["bump"], "minor")

    def test_unconditionally_skipped_fields_do_not_decide_minor(self):
        self.repo.replace(TYPES, "    pub tags: Vec<String>,\n",
                          "    pub tags: Vec<String>,\n"
                          "    #[serde(skip)]\n"
                          "    pub local_cache: Option<String>,\n"
                          "    #[serde(skip_serializing)]\n"
                          "    pub transient_state: Option<String>,\n")
        self.repo.commit("feat: Add local task state [ORB-52] (#1)")
        self.repo.git("tag", "v0.35.1")

        report = self.report("--range", "v0.35.0..v0.35.1")
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["next_version"], "0.35.1")

    def test_same_line_skipped_fields_do_not_decide_minor(self):
        self.repo.replace(TYPES, "    pub tags: Vec<String>,\n",
                          "    pub tags: Vec<String>,\n"
                          '    #[doc = "local only"] #[serde(skip)]\n'
                          "    pub local_cache: Option<String>,\n"
                          '    #[doc = "transient only"] #[serde(skip_serializing)]\n'
                          "    pub transient_state: Option<String>,\n")
        self.repo.commit("feat: Add local task state on shared lines [ORB-52] (#1)")
        self.repo.git("tag", "v0.35.1")

        report = self.report("--range", "v0.35.0..v0.35.1")
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["next_version"], "0.35.1")

    def test_quoted_serde_examples_do_not_hide_persisted_fields(self):
        additions = (
            '    #[doc = "Persisted field; unlike #[serde(skip)], it is on disk."]\n'
            "    pub documented_skip: Option<String>,\n"
            '    #[doc = "Persisted field; unlike #[serde(skip_serializing)], it is on disk."]\n'
            "    pub documented_skip_serializing: Option<String>,\n"
            '    #[serde(rename = "#[serde(skip)]")]\n'
            "    pub renamed_example: Option<String>,\n"
        )
        self.repo.replace(TYPES, "    pub tags: Vec<String>,\n",
                          "    pub tags: Vec<String>,\n" + additions)
        self.repo.commit("feat: Add persisted task envelope fields [ORB-2]")
        self.repo.git("tag", "v0.35.1")

        report = self.report("--range", "v0.35.0..v0.35.1")
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["next_version"], "0.36.0")
        self.assertEqual(self.signals(report), {
            ("ORB-2", "persisted-field",
             "field `documented_skip` added to deny_unknown_fields type `TaskEnvelopeV2`"),
            ("ORB-2", "persisted-field",
             "field `documented_skip_serializing` added to deny_unknown_fields type `TaskEnvelopeV2`"),
            ("ORB-2", "persisted-field",
             "field `renamed_example` added to deny_unknown_fields type `TaskEnvelopeV2`"),
        })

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

        self.repo.replace(TYPES, "    pub tags: Vec<String>,\n",
                          "    pub tags: Vec<String>,\n" + additions)
        self.repo.replace(TYPES, "pub struct CommentedDeny {\n    pub first: String,\n",
                          "pub struct CommentedDeny {\n    pub first: String,\n    pub second: String,\n")
        self.repo.commit("feat: Exercise persisted-field scanner edge cases [ORB-5]")
        self.repo.git("tag", "v0.35.2")

        report = self.report("--range", "v0.35.1..v0.35.2")
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(self.signals(report), {
            ("ORB-5", "persisted-field",
             "field `after_comment_braces` added to deny_unknown_fields type `TaskEnvelopeV2`"),
            ("ORB-5", "persisted-field",
             "field `inline_attr_field` added to deny_unknown_fields type `TaskEnvelopeV2`"),
            ("ORB-5", "persisted-field",
             "field `raw_string_rename_field` added to deny_unknown_fields type `TaskEnvelopeV2`"),
        })

    def test_rustfmt_normalized_quoted_serde_examples_decide_minor(self):
        additions = (
            '    #[doc="Persisted field; unlike #[serde(skip)], it is on disk."]\n'
            "    pub documented_skip: Option<String>,\n"
            '    #[doc="Persisted field; unlike #[serde(skip_serializing)], it is on disk."]\n'
            "    pub documented_skip_serializing: Option<String>,\n"
        )
        self.repo.replace(TYPES, "    pub tags: Vec<String>,\n",
                          "    pub tags: Vec<String>,\n" + additions)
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
        self.repo.commit("feat: Add documented persisted fields [ORB-3]")
        self.repo.git("tag", "v0.35.1")

        report = self.report("--range", "v0.35.0..v0.35.1")
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["next_version"], "0.36.0")
        self.assertEqual(self.signals(report), {
            ("ORB-3", "persisted-field",
             "field `documented_skip` added to deny_unknown_fields type `TaskEnvelopeV2`"),
            ("ORB-3", "persisted-field",
             "field `documented_skip_serializing` added to deny_unknown_fields type `TaskEnvelopeV2`"),
        })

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
        tools[1]["inputSchema"]["properties"]["status"] = {"type": "string"}
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Filter task list by status [ORB-21] (#2)")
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
        self.repo.commit("feat: New pipeline [ORB-23] (#4)")
        self.repo.git("tag", "v0.35.1")

        report = self.report("--range", "v0.35.0..v0.35.1")
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["next_version"], "0.35.1")
        self.assertEqual(report["changelog_breaking"], [])

    def test_new_properties_on_open_mcp_schema(self):
        tools = self.repo.mcp()
        tools[0]["inputSchema"] = {}
        self.repo.write_mcp(tools)
        self.repo.commit("chore: Open input schema [ORB-80]")
        self.repo.git("tag", "-f", "v0.35.0")

        tools[0]["inputSchema"] = {"properties": {"a": {}, "b": True,
                                                   "c": {"description": "free"},
                                                   "d": {"properties": {"x": {}}}}}
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Describe open properties [ORB-81]")
        report = self.report()
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")

        for child in ({"type": "string"}, False,
                      {"properties": {"nested": {"required": ["x"]}}}):
            with self.subTest(child=child):
                self.repo.git("reset", "--hard", "v0.35.0")
                tools[0]["inputSchema"] = {"properties": {"a": child}}
                self.repo.write_mcp(tools)
                self.repo.commit("feat: Constrain property [ORB-82]")
                report = self.report()
                self.assertIn(("ORB-82", "mcp-schema",
                               "`orbit_task_show` `inputSchema` properties constraint added"),
                              self.signals(report))
                self.assertEqual(report["bump"], "minor")

    def test_required_children_of_new_optional_mcp_object_decide_patch(self):
        tools = self.repo.mcp()
        tools[0]["inputSchema"]["properties"]["options"] = {
            "type": "object",
            "properties": {"mode": {"type": "string"}},
            "required": ["mode"],
        }
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add optional task options [ORB-49] (#1)")

        report = self.report()
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["next_version"], "0.35.1")

    def test_required_field_added_to_existing_mcp_object_decides_minor(self):
        tools = self.repo.mcp()
        tools[0]["inputSchema"]["properties"]["options"] = {
            "type": "object",
            "properties": {"mode": {"type": "string"}},
        }
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add optional task options [ORB-50] (#1)")

        tools = self.repo.mcp()
        tools[0]["inputSchema"]["properties"]["options"]["required"] = ["mode"]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Require option mode [ORB-51] (#2)")

        report = self.report()
        self.assertEqual(self.signals(report), {
            ("ORB-51", "mcp-schema",
             "`orbit_task_show` property `inputSchema.options.mode` newly required"),
        })
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["next_version"], "0.36.0")

    def test_allof_required_on_existing_mcp_object_decides_minor(self):
        tools = self.repo.mcp()
        tools[0]["inputSchema"]["allOf"] = [{"required": ["view"]}]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Require view via allOf [ORB-52] (#1)")

        report = self.report()
        self.assertEqual([(s["task"], s["signal"]) for s in report["signals"]],
                         [("ORB-52", "mcp-schema")])
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["next_version"], "0.36.0")

    def _write_conditional_schema(self):
        tools = self.repo.mcp()
        tools[0]["inputSchema"]["allOf"] = [{
            "if": {"required": ["fields"]},
            "then": {
                "required": ["id"],
                "propertyNames": {"enum": ["id", "view", "fields"]},
                "properties": {"view": {"type": "string"}},
            },
            "else": {"required": ["id"]},
        }]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add conditional contract [ORB-53] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")

    def _assert_conditional_change_is_breaking(self, mutate, detail):
        self._write_conditional_schema()
        tools = self.repo.mcp()
        mutate(tools[0]["inputSchema"]["allOf"][0])
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Change conditional contract [ORB-54] (#2)")
        report = self.report()
        self.assertEqual(self.signals(report), {("ORB-54", "mcp-schema", detail)})
        self.assertEqual(report["bump"], "minor")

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

        self.assertEqual(self.signals(self.report()), {
            ("ORB-49", "deprecated-key", "`workflow.before_move` added to DEPRECATED_CONFIG_KEYS"),
            ("ORB-51", "deprecated-key", "`workflow.after_move` added to DEPRECATED_CONFIG_KEYS"),
        })

    def test_conditional_then_required_decides_minor(self):
        self._assert_conditional_change_is_breaking(
            lambda branch: branch["then"]["required"].append("view"),
            "`orbit_task_show` property `inputSchema[then].view` newly required")

    def test_conditional_else_required_decides_minor(self):
        self._assert_conditional_change_is_breaking(
            lambda branch: branch["else"]["required"].append("view"),
            "`orbit_task_show` property `inputSchema[else].view` newly required")

    def test_moving_root_required_into_existing_else_decides_patch(self):
        self._write_conditional_schema()
        tools = self.repo.mcp()
        # `id` was required of every request at the root; now only the else
        # branch requires it, so every former request still validates.
        tools[0]["inputSchema"]["required"] = [
            name for name in tools[0]["inputSchema"]["required"] if name != "id"]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Move id requirement into else [ORB-54] (#2)")
        report = self.report()
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")

    def test_new_requirement_in_else_stays_minor_when_root_did_not_require_it(self):
        self._write_conditional_schema()
        tools = self.repo.mcp()
        tools[0]["inputSchema"]["allOf"][0]["else"]["required"].append("view")
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Require view in else [ORB-54] (#2)")
        report = self.report()
        self.assertEqual(self.signals(report), {
            ("ORB-54", "mcp-schema",
             "`orbit_task_show` property `inputSchema[else].view` newly required")})
        self.assertEqual(report["bump"], "minor")

    def test_conditional_property_names_enum_drop_decides_minor(self):
        self._assert_conditional_change_is_breaking(
            lambda branch: branch["then"]["propertyNames"]["enum"].remove("view"),
            "`orbit_task_show` `inputSchema{allOf0}[then][propertyNames]` "
            'enum value "view" removed')

    def test_conditional_then_property_removal_decides_minor(self):
        self._assert_conditional_change_is_breaking(
            lambda branch: branch["then"]["properties"].pop("view"),
            "`orbit_task_show` property `inputSchema{allOf0}[then].view` "
            "removed or renamed")

    def test_conditional_additive_changes_decide_patch(self):
        self._write_conditional_schema()
        tools = self.repo.mcp()
        branch = tools[0]["inputSchema"]["allOf"][0]
        branch["then"]["propertyNames"]["enum"].append("limit")
        branch["then"]["required"] = []
        branch["if"]["required"].append("view")
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Relax conditional contract [ORB-54] (#2)")
        report = self.report()
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")

    def _write_guarded_request_schema(self):
        # Shape of orbit_task_add: a request_id-mode `then`, and an `else`
        # that demands `complexity`, which neither the root nor `then` does.
        tools = self.repo.mcp()
        tools[0]["inputSchema"]["allOf"] = [{
            "if": {"required": ["request_id"]},
            "then": {"required": ["id", "view"]},
            "else": {"required": ["id", "complexity"]},
        }]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add guarded request contract [ORB-53] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")

    def test_conditional_if_edit_into_stricter_else_decides_minor(self):
        self._write_guarded_request_schema()
        tools = self.repo.mcp()
        # `{id, request_id, view}` was valid; with `crew` also selecting the
        # `then` branch it now falls into `else` and lacks `complexity`.
        tools[0]["inputSchema"]["allOf"][0]["if"]["required"].append("crew")
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Narrow guarded request selector [ORB-54] (#2)")
        report = self.report()
        self.assertEqual(self.signals(report), {(
            "ORB-54", "mcp-schema",
            "`orbit_task_show` `inputSchema{allOf0}` conditional `if` edited: "
            "instances it moves into `else` meet a stricter branch and now "
            "requires `complexity`")})
        self.assertEqual(report["bump"], "minor")

    def test_conditional_if_edit_into_stricter_then_decides_minor(self):
        self._write_guarded_request_schema()
        tools = self.repo.mcp()
        # Dropping the selector name sends requests without `request_id` to
        # `then`, which demands `view`.
        tools[0]["inputSchema"]["allOf"][0]["if"] = {"required": []}
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Widen guarded request selector [ORB-54] (#2)")
        report = self.report()
        self.assertEqual(report["bump"], "minor")
        self.assertEqual({detail for _, _, detail in self.signals(report)}, {
            "`orbit_task_show` `inputSchema{allOf0}` conditional `if` edited: "
            "instances it moves into `then` meet a stricter branch and now "
            "requires `view`"})

    def test_conditional_selector_only_edit_into_looser_else_stays_patch(self):
        self._write_conditional_schema()
        tools = self.repo.mcp()
        # Requests that left `then` land in `else`, which asks only for the
        # root-required `id`, so nothing previously valid is rejected.
        tools[0]["inputSchema"]["allOf"][0]["if"]["required"].append("view")
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Narrow conditional selector [ORB-54] (#2)")
        report = self.report()
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")

    def _write_nested_payload_conditional(self, then_payload, else_payload):
        tools = self.repo.mcp()
        tools[0]["inputSchema"]["allOf"] = [{
            "if": {"required": ["a"]},
            "then": {"properties": {"payload": then_payload}},
            "else": {"properties": {"payload": else_payload}},
        }]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add nested payload conditional [ORB-53] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")
        tools[0]["inputSchema"]["allOf"][0]["if"]["required"].append("c")
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Narrow nested payload selector [ORB-54] (#2)")
        return self.report()

    def test_conditional_if_edit_into_nested_required_else_decides_minor(self):
        # `{a, payload: {}}` was valid; with `c` also selecting `then` it falls
        # into `else` and its payload now lacks `b`.
        report = self._write_nested_payload_conditional({}, {"required": ["b"]})
        self.assertEqual(report["bump"], "minor")
        self.assertEqual([(s["task"], s["signal"]) for s in report["signals"]],
                         [("ORB-54", "mcp-schema")])

    def test_conditional_if_edit_between_equal_nested_requirements_stays_patch(self):
        report = self._write_nested_payload_conditional(
            {"required": ["b"]}, {"required": ["b"]})
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")

    def test_conditional_if_edit_into_weaker_nested_required_else_stays_patch(self):
        # Requests that have `a` and lack `c` leave `then`, which requires
        # payload `b` and `d`, and land in `else`, which requires only `b`.
        report = self._write_nested_payload_conditional(
            {"required": ["b", "d"]}, {"required": ["b"]})
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["next_version"], "0.35.1")

    def test_conditional_if_edit_into_stricter_nested_required_else_decides_minor(self):
        # `{a, payload: {b}}` was valid under `then`. With `c` also selecting
        # `then` it falls into `else` and its payload now lacks `d`.
        report = self._write_nested_payload_conditional(
            {"required": ["b"]}, {"required": ["b", "d"]})
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["next_version"], "0.36.0")
        self.assertEqual(self.signals(report), {(
            "ORB-54", "mcp-schema",
            "`orbit_task_show` `inputSchema{allOf0}` conditional `if` edited: "
            "instances it moves into `else` meet a stricter branch")})

    def _assert_selector_edit_into_else_is_minor(self, report):
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(self.signals(report), {(
            "ORB-54", "mcp-schema",
            "`orbit_task_show` `inputSchema{allOf0}` conditional `if` edited: "
            "instances it moves into `else` meet a stricter branch")})

    def test_conditional_if_edit_into_const_literal_else_decides_minor(self):
        # A payload equal to `{required: [b, d]}` passed `then`. With `c` also
        # selecting `then` it falls into `else`, whose const object is
        # `{required: [b]}`: literal equality rejects the payload.
        report = self._write_nested_payload_conditional(
            {"const": {"required": ["b", "d"]}}, {"const": {"required": ["b"]}})
        self._assert_selector_edit_into_else_is_minor(report)

    def test_conditional_if_edit_into_enum_literal_else_decides_minor(self):
        # Same shape as the const case, with the object as one enum member.
        report = self._write_nested_payload_conditional(
            {"enum": [{"required": ["b", "d"]}]}, {"enum": [{"required": ["b"]}]})
        self._assert_selector_edit_into_else_is_minor(report)

    def test_conditional_if_edit_into_max_contains_branch_decides_minor(self):
        # `[{b, d}, {b}]` matched `then`'s `contains` on one item only. In
        # `else`, the weaker `contains` matches both items and breaks
        # `maxContains: 1`.
        report = self._write_nested_payload_conditional(
            {"type": "array", "contains": {"required": ["b", "d"]}, "maxContains": 1},
            {"type": "array", "contains": {"required": ["b"]}, "maxContains": 1})
        self._assert_selector_edit_into_else_is_minor(report)

    def _commit_added_payload_then(self, then_required):
        tools = self.repo.mcp()
        tools[0]["inputSchema"]["properties"]["payload"] = {"required": ["b"]}
        tools[0]["inputSchema"]["allOf"] = [{
            "if": {"required": ["a"]},
            "else": {"properties": {"payload": {"required": []}}},
        }]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Require payload b at the root [ORB-53] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")
        tools[0]["inputSchema"]["allOf"][0]["then"] = {
            "properties": {"payload": {"required": then_required}},
        }
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add then payload requirement [ORB-54] (#2)")
        return self.report()

    def test_added_then_repeating_enclosing_nested_requirement_stays_patch(self):
        report = self._commit_added_payload_then(["b"])
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["next_version"], "0.35.1")

    def test_added_then_with_new_nested_requirement_decides_minor(self):
        report = self._commit_added_payload_then(["c"])
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(self.signals(report), {(
            "ORB-54", "mcp-schema",
            "`orbit_task_show` `inputSchema{allOf0}` conditional `then` branch added")})

    def test_adding_conditional_contract_decides_minor(self):
        self._write_guarded_request_schema()
        report = self.report("--range", "v0.35.0~1..v0.35.0")
        self.assertEqual(report["bump"], "minor")
        self.assertEqual([(s["task"], s["signal"]) for s in report["signals"]],
                         [("ORB-53", "mcp-schema")])

    def test_allof_reorder_and_moving_shared_branch_requirement_to_root_stay_patch(self):
        tools = self.repo.mcp()
        tools[0]["inputSchema"] = {
            "type": "object",
            "allOf": [
                {"if": {"required": ["fields"]},
                 "then": {"required": ["id", "view"]},
                 "else": {"required": ["id", "view"]}},
                {"properties": {"id": {"type": "string"}, "view": {"type": "string"},
                                "fields": {"type": "array"}}},
            ],
        }
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Prepare allOf conditional baseline [ORB-53] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")

        tools[0]["inputSchema"] = {
            "type": "object",
            "required": ["id", "view"],
            "allOf": [
                {"properties": {"id": {"type": "string"}, "view": {"type": "string"},
                                "fields": {"type": "array"}}},
                {"if": {"required": ["fields"]},
                 "then": {},
                 "else": {}},
            ],
        }
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Reorder allOf and hoist shared requirement [ORB-54] (#2)")
        report = self.report()
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")

    def _write_sibling_conditional_baseline(self, first_then):
        tools = self.repo.mcp()
        tools[0]["inputSchema"] = {
            "type": "object",
            "allOf": [
                {"if": {"required": ["a"]}, "then": first_then},
                {"if": {"required": ["b"]}, "then": {}},
            ],
        }
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add sibling conditionals [ORB-53] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")
        return tools

    def test_sibling_selector_does_not_guarantee_edited_then_requirement(self):
        # `{"b": 0}` was valid; the second arm is selected by `b` alone, so
        # the first arm's selector on `a` guarantees nothing there.
        tools = self._write_sibling_conditional_baseline({})
        tools[0]["inputSchema"]["allOf"][1]["then"] = {"required": ["a"]}
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Require a in the b arm [ORB-54] (#2)")
        report = self.report()
        self.assertEqual(self.signals(report), {
            ("ORB-54", "mcp-schema",
             "`orbit_task_show` property `inputSchema[then].a` newly required")})
        self.assertEqual(report["bump"], "minor")

    def test_false_sibling_then_does_not_mask_edited_then_requirement(self):
        # The first arm's `false` only rejects requests carrying `a`; `{"b": 0}`
        # was valid and now lacks `c`.
        tools = self._write_sibling_conditional_baseline(False)
        tools[0]["inputSchema"]["allOf"][1]["then"] = {"required": ["c"]}
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Require c in the b arm [ORB-54] (#2)")
        report = self.report()
        self.assertEqual(self.signals(report), {
            ("ORB-54", "mcp-schema",
             "`orbit_task_show` property `inputSchema[then].c` newly required")})
        self.assertEqual(report["bump"], "minor")

    def test_reordering_arms_around_a_false_then_stays_patch(self):
        tools = self._write_sibling_conditional_baseline(False)
        tools[0]["inputSchema"]["allOf"].reverse()
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Reorder arms around a false then [ORB-54] (#2)")
        report = self.report()
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")

    def test_reordered_siblings_with_own_selector_requirement_stay_patch(self):
        tools = self._write_sibling_conditional_baseline({})
        arms = tools[0]["inputSchema"]["allOf"]
        arms[1]["then"] = {"required": ["b"]}
        arms.reverse()
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Reorder arms and require b under b [ORB-54] (#2)")
        report = self.report()
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")

    def test_unreachable_literal_conditional_arms_stay_patch_and_reachable_decide_minor(self):
        # Changes inside `then` under `if: false` or `else` under `if: true`
        # (including alongside another allOf conditional sharing `[then]`/`[else]`)
        # cannot reject any input and must stay patch with no MCP signal.
        unreachable_cases = (
            ("false-then-required", {"if": False, "then": {}}, {"if": False, "then": {"required": ["a"]}}),
            ("false-then-type", {"if": False, "then": {}}, {"if": False, "then": {"type": "string"}}),
            ("false-then-false", {"if": False, "then": {"type": "string"}}, {"if": False, "then": False}),
            ("true-else-required", {"if": True, "else": {}}, {"if": True, "else": {"required": ["a"]}}),
            ("empty-if-else-required", {"if": {}, "else": {}}, {"if": {}, "else": {"required": ["a"]}}),
            (
                "allof-sibling-false-then-required",
                {"allOf": [{"if": False, "then": {}}, {"if": {"required": ["x"]}, "then": {}}]},
                {"allOf": [{"if": False, "then": {"required": ["a"]}}, {"if": {"required": ["x"]}, "then": {}}]},
            ),
            (
                "allof-sibling-true-else-required",
                {"allOf": [{"if": True, "else": {}}, {"if": {"required": ["x"]}, "else": {}}]},
                {"allOf": [{"if": True, "else": {"required": ["a"]}}, {"if": {"required": ["x"]}, "else": {}}]},
            ),
        )
        for label, before, after in unreachable_cases:
            with self.subTest(kind="unreachable", label=label):
                self.assertTrue(schema_accepts_instance(before, {}))
                self.assertTrue(schema_accepts_instance(after, {}))
                tools = self.repo.mcp()
                tools[0]["inputSchema"] = before
                self.repo.write_mcp(tools)
                self.repo.commit("chore: prepare unreachable conditional arm [ORB-26158]")
                self.repo.git("tag", "-f", "v0.35.0")
                tools[0]["inputSchema"] = after
                self.repo.write_mcp(tools)
                self.repo.commit("feat: edit unreachable conditional arm [ORB-26158]")
                report = self.report()
                self.assertEqual(report["signals"], [])
                self.assertEqual(report["bump"], "patch")

        # The same constraint edit in the reachable arm (or flipping `if` from
        # false to true so the constrained `then` becomes reachable) rejects `{}`
        # and must emit an MCP schema signal and recommend minor.
        reachable_cases = (
            (
                "false-else-required",
                {"if": False, "else": {}},
                {"if": False, "else": {"required": ["a"]}},
                "`orbit_task_show` property `inputSchema[else].a` newly required",
            ),
            (
                "true-then-required",
                {"if": True, "then": {}},
                {"if": True, "then": {"required": ["a"]}},
                "`orbit_task_show` property `inputSchema[then].a` newly required",
            ),
            (
                "false-to-true-exposes-then-required",
                {"if": False, "then": {"required": ["a"]}},
                {"if": True, "then": {"required": ["a"]}},
                "`orbit_task_show` `inputSchema` conditional `if` edited: "
                "instances it moves into `then` meet a stricter branch and now requires `a`",
            ),
        )
        for label, before, after, detail in reachable_cases:
            with self.subTest(kind="reachable", label=label):
                self.assertTrue(schema_accepts_instance(before, {}))
                self.assertFalse(schema_accepts_instance(after, {}))
                tools = self.repo.mcp()
                tools[0]["inputSchema"] = before
                self.repo.write_mcp(tools)
                self.repo.commit("chore: prepare reachable conditional arm [ORB-26158]")
                self.repo.git("tag", "-f", "v0.35.0")
                tools[0]["inputSchema"] = after
                self.repo.write_mcp(tools)
                self.repo.commit("feat: edit reachable conditional arm [ORB-26158]")
                report = self.report()
                self.assertEqual(report["bump"], "minor")
                self.assertEqual(self.signals(report), {("ORB-26158", "mcp-schema", detail)})

    def test_unreadable_mcp_baseline_refuses_a_recommendation(self):
        def advance_baseline(write):
            write()
            self.repo.commit("chore: prepare baseline snapshot [ORB-60]")
            self.repo.git("tag", "-f", "v0.35.0")
            return self.repo.git("rev-parse", "HEAD").strip()

        # Controls: an absent path and a valid empty catalog accept a first catalog.
        for label, baseline in (("absent", None), ("empty-array", "[]"),
                                ("empty-tools", '{"tools": []}')):
            with self.subTest(control=label):
                advance_baseline(lambda: self.repo.remove(MCP) if baseline is None
                                 else self.repo.write(MCP, baseline + "\n"))
                self.repo.write_mcp(MCP_TOOLS)
                self.repo.commit("feat: add the first catalog [ORB-61] (#1)")
                report = self.report()
                self.assertEqual(report["signals"], [])
                self.assertEqual(report["bump"], "patch")
        # A readable baseline still reports a removed tool.
        advance_baseline(lambda: self.repo.write_mcp(MCP_TOOLS))
        self.repo.write_mcp(MCP_TOOLS[1:])
        self.repo.commit("feat: drop a tool [ORB-62] (#2)")
        report = self.report()
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(self.signals(report), {
            ("ORB-62", "mcp-schema", f"tool `{MCP_TOOLS[0]['name']}` removed")})

        # A baseline object without `tools` or with a non-array one is refused.
        for label, baseline in (("no-tools", '{"version": 1}'), ("scalar-tools", '{"tools": 3}'),
                                ("null", "null")):
            with self.subTest(refused=label):
                base = advance_baseline(lambda: self.repo.write(MCP, baseline + "\n"))
                self.repo.write_mcp(MCP_TOOLS[1:])
                self.repo.commit("feat: replace the catalog [ORB-63] (#3)")
                stderr = self.refused_survey()
                self.assertIn(base, stderr)
                self.assertIn(MCP, stderr)

        # A tree that lists the baseline blob but cannot read it is refused too.
        base = advance_baseline(lambda: self.repo.write_mcp(MCP_TOOLS[:1]))
        blob = self.repo.git("rev-parse", f"{base}:{MCP}").strip()
        (self.repo.root / ".git/objects" / blob[:2] / blob[2:]).unlink()
        self.repo.write_mcp(MCP_TOOLS)
        self.repo.commit("feat: grow the catalog [ORB-64] (#4)")
        stderr = self.refused_survey()
        self.assertIn(base, stderr)
        self.assertIn(MCP, stderr)

    def test_help_removal_is_found_when_repo_is_a_subdirectory(self):
        self.repo.write("tools/note.txt", "x\n")
        self.repo.remove(f"{GOLDENS}/task/show.txt")
        self.repo.commit("feat: Remove task show [ORB-55] (#1)")
        report = json.loads(subprocess.run(
            [sys.executable, str(SCRIPT), "--repo", str(self.repo.root / "tools"),
             "--offline", "--json"],
            env=git_environment(self.repo.env), capture_output=True, text=True,
            timeout=self_test_hang.HANG_CEILING_SECONDS, check=True).stdout)
        self.assertIn(("ORB-55", "cli-help"),
                      {(s["task"], s["signal"]) for s in report["signals"]})

    def test_front_inserted_anyof_alternative_is_additive(self):
        # An inserted anyOf branch only admits input: {"view", "fields"} still
        # matches, so the decision stays patch.
        tools = self.repo.mcp()
        schema = tools[0]["inputSchema"]
        schema.pop("anyOf", None)
        schema.pop("oneOf", None)
        schema["anyOf"] = [{"required": ["view"]}, {"required": ["mode"]}]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add anyOf alternatives [ORB-58] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")

        schema["anyOf"].insert(0, {"required": ["fields"]})
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Insert anyOf alternative at front [ORB-59] (#2)")

        report = self.report("--range", "v0.35.0..HEAD")
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["next_version"], "0.35.1")

    def test_front_inserted_overlapping_oneof_alternative_decides_minor(self):
        # oneOf demands exactly one match: {"view", "fields"} matched only
        # required(view) before, and matches required(fields) too after, so
        # the front insertion rejects formerly valid input (ORB-19558).
        tools = self.repo.mcp()
        schema = tools[0]["inputSchema"]
        schema.pop("anyOf", None)
        schema.pop("oneOf", None)
        schema["oneOf"] = [{"required": ["view"]}, {"required": ["mode"]}]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add oneOf alternatives [ORB-58] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")

        schema["oneOf"].insert(0, {"required": ["fields"]})
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Insert oneOf alternative at front [ORB-59] (#2)")

        report = self.report("--range", "v0.35.0..HEAD")
        self.assertEqual(self.signals(report), {
            ("ORB-59", "mcp-schema",
             "`orbit_task_show` `inputSchema{oneOf0}` oneOf alternative "
             "overlaps an existing alternative"),
        })
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["next_version"], "0.36.0")

    def test_closing_additional_properties_decides_minor_and_reopening_is_additive(self):
        tools = self.repo.mcp()
        schema = tools[0]["inputSchema"]
        schema["additionalProperties"] = True
        self.repo.write_mcp(tools)
        self.repo.commit("chore: prepare open object fixture [ORB-64]")
        self.repo.git("tag", "-f", "v0.35.0")

        schema["additionalProperties"] = False
        self.repo.write_mcp(tools)
        self.repo.commit("fix: Close MCP object [ORB-65]")
        report = self.report()
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(self.signals(report), {
            ("ORB-65", "mcp-schema",
             "`orbit_task_show` `inputSchema` additionalProperties closed"),
        })

        self.repo.git("tag", "-f", "v0.35.0")
        del schema["additionalProperties"]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Reopen MCP object [ORB-66]")
        report = self.report()
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["signals"], [])

    def test_mcp_output_type_widening_and_equivalent_rewrite(self):
        tools = self.repo.mcp()
        tools[0]["outputSchema"] = {"type": "object", "properties": {
            "payload": {"type": "integer"}}}
        self.repo.write_mcp(tools)
        self.repo.commit("chore: prepare output type fixture [ORB-64]")
        self.repo.git("tag", "-f", "v0.35.0")

        tools[0]["outputSchema"]["properties"]["payload"]["type"] = "number"
        self.repo.write_mcp(tools)
        self.repo.commit("feat: widen output type [ORB-65]")
        report = self.report()
        self.assertEqual(report["bump"], "minor")
        self.assertIn(("ORB-65", "mcp-schema",
                       '`orbit_task_show` `outputSchema.payload` type "integer" → "number"'),
                      self.signals(report))

        self.repo.git("tag", "-f", "v0.35.0")
        tools[0]["outputSchema"]["properties"]["payload"]["type"] = ["integer", "number"]
        self.repo.write_mcp(tools)
        self.repo.commit("chore: rewrite equivalent output type [ORB-66]")
        report = self.report()
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["signals"], [])

        self.repo.git("tag", "-f", "v0.35.0")
        tools[0]["inputSchema"]["properties"]["id"]["type"] = "integer"
        self.repo.write_mcp(tools)
        self.repo.commit("feat: narrow input type [ORB-67]")
        report = self.report()
        self.assertEqual(report["bump"], "minor")
        self.assertIn(("ORB-67", "mcp-schema",
                       '`orbit_task_show` `inputSchema.id` type "string" → "integer"'),
                      self.signals(report))

    def test_removing_output_type_alone_decides_minor(self):
        tools = self.repo.mcp()
        tools[0]["outputSchema"] = {"type": "integer"}
        self.repo.write_mcp(tools)
        self.repo.commit("chore: prepare output type")
        self.repo.git("tag", "-f", "v0.35.0")
        del tools[0]["outputSchema"]["type"]
        self.repo.write_mcp(tools)
        self.repo.commit("chore: remove output type [ORB-65]")
        report = self.report()
        self.assertEqual(report["bump"], "minor")
        self.assertIn(("ORB-65", "mcp-schema",
                       "`orbit_task_show` `outputSchema` type constraint removed"),
                      self.signals(report))

    def test_removing_type_inside_oneof_decides_minor_with_additive_controls(self):
        tools = self.repo.mcp()
        tools[0]["inputSchema"] = {"oneOf": [{"type": "string"}, {"type": "integer"}]}
        tools[0]["outputSchema"] = {"type": "string"}
        self.repo.write_mcp(tools)
        self.repo.commit("chore: prepare oneOf type fixture [ORB-64]")
        self.repo.git("tag", "-f", "v0.35.0")

        # Integer 1 matched only the integer branch before; now it matches both.
        del tools[0]["inputSchema"]["oneOf"][0]["type"]
        del tools[0]["outputSchema"]["type"]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Relax MCP types [ORB-65]")
        report = self.report()
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(self.signals(report), {
            ("ORB-65", "mcp-schema",
             "`orbit_task_show` `inputSchema{oneOf0}` type constraint removed "
             "inside oneOf alternative"),
            ("ORB-65", "mcp-schema",
             "`orbit_task_show` `outputSchema` type constraint removed"),
        })

        tools[0]["inputSchema"]["oneOf"][0] = {"type": "string"}
        self.repo.write_mcp(tools)
        self.repo.commit("chore: restore disjoint alternatives [ORB-66]")
        self.repo.git("tag", "-f", "v0.35.0")
        tools[0]["inputSchema"]["oneOf"].insert(0, {"type": "boolean"})
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add disjoint alternative [ORB-67]")
        report = self.report()
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["signals"], [])

    def test_conditional_selector_edit_inside_oneof_needs_a_constraining_arm(self):
        # With empty `then` and no `else` the branch accepts every instance in
        # both revisions, so moving the selector changes nothing (ORB-26156).
        tools = self.repo.mcp()
        tools[0]["inputSchema"] = {"oneOf": [
            {"if": {"required": ["a"]}, "then": {}}, {"type": "string"}]}
        self.repo.write_mcp(tools)
        self.repo.commit("chore: prepare unconstrained oneOf conditional [ORB-26156]")
        self.repo.git("tag", "-f", "v0.35.0")
        tools[0]["inputSchema"]["oneOf"][0]["if"]["required"] = ["b"]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Move unconstrained selector [ORB-26157]")
        report = self.report()
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")

        # A constrained arm makes the selector decide which instances are held
        # to it: {"a": 1} matched only the second branch before; once the
        # selector also needs `b` the first branch accepts it too, so oneOf
        # rejects it.
        tools[0]["inputSchema"]["oneOf"] = [
            {"type": "object", "if": {"required": ["a"]}, "then": {"required": ["c"]}},
            {"type": "object", "required": ["a"]},
        ]
        self.repo.write_mcp(tools)
        self.repo.commit("chore: prepare constrained oneOf conditional [ORB-26158]")
        self.repo.git("tag", "-f", "v0.35.0")
        tools[0]["inputSchema"]["oneOf"][0]["if"]["required"] = ["a", "b"]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Narrow constrained selector [ORB-26159]")
        report = self.report()
        self.assertEqual(report["bump"], "minor")
        self.assertIn("conditional `if` edited inside oneOf alternative",
                      "\n".join(sig["detail"] for sig in report["signals"]))

    def test_oneof_branch_relaxations_decide_minor_but_root_relaxations_stay_patch(self):
        tools = self.repo.mcp()
        tools[0]["inputSchema"] = {
            "type": "object",
            "properties": {
                "id": {"type": "string"},
                "view": {"type": "string"},
                "mode": {"type": "string"},
                "fields": {"type": "array"},
            },
            "required": ["id", "view"],
        }
        tools[0]["outputSchema"] = {"type": "string", "enum": ["a"]}
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add root schema controls [ORB-60] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")

        tools[0]["inputSchema"]["required"] = ["id"]
        tools[0]["outputSchema"]["enum"].append("b")
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Relax root schemas [ORB-61] (#2)")

        report = self.report("--range", "v0.35.0..HEAD")
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["next_version"], "0.35.1")

        tools[0]["inputSchema"] = {
            "type": "object",
            "properties": {
                "id": {"type": "string"},
                "view": {"type": "string"},
                "mode": {"type": "string"},
                "fields": {"type": "array"},
            },
            "required": ["id"],
            "oneOf": [
                {"required": ["view", "mode"]},
                {"required": ["fields"]},
            ],
        }
        tools[0]["outputSchema"] = {
            "oneOf": [
                {
                    "properties": {"kind": {"enum": ["a"]}},
                    "required": ["kind"],
                },
                {"required": ["fields"]},
            ],
        }
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add oneOf schema controls [ORB-62] (#3)")
        self.repo.git("tag", "-f", "v0.35.0")

        tools[0]["inputSchema"]["oneOf"][0]["required"] = ["view"]
        tools[0]["outputSchema"]["oneOf"][0]["properties"]["kind"]["enum"].append("b")
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Relax oneOf branch schemas [ORB-63] (#4)")

        report = self.report("--range", "v0.35.0..HEAD")
        self.assertEqual(self.signals(report), {
            ("ORB-63", "mcp-schema",
             "`orbit_task_show` property `inputSchema{oneOf0}.mode` "
             "no longer required inside oneOf alternative"),
            ("ORB-63", "mcp-schema",
             "`orbit_task_show` `outputSchema{oneOf0}.kind` "
             "enum value \"b\" added inside oneOf alternative"),
        })
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["next_version"], "0.36.0")

    def test_removing_enum_keyword_inside_oneof_decides_minor(self):
        tools = self.repo.mcp()
        tools[0]["inputSchema"] = {
            "type": "object",
            "oneOf": [
                {
                    "properties": {"kind": {"enum": ["a"]}},
                    "required": ["kind"],
                },
                {"required": ["fields"]},
            ],
        }
        self.repo.write_mcp(tools)
        self.repo.commit("chore: prepare oneOf enum fixture [ORB-64]")
        self.repo.git("tag", "-f", "v0.35.0")

        # {"kind":"b","fields":[]} matches only the second branch before
        # this edit, then both branches after it, so oneOf rejects it.
        del tools[0]["inputSchema"]["oneOf"][0]["properties"]["kind"]["enum"]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Remove enum constraint [ORB-65]")

        report = self.report("--range", "v0.35.0..HEAD")
        self.assertEqual(self.signals(report), {
            ("ORB-65", "mcp-schema",
             "`orbit_task_show` `inputSchema{oneOf0}.kind` enum constraint removed "
             "inside oneOf alternative"),
        })
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["next_version"], "0.36.0")

    def test_removing_properties_keyword_inside_oneof_decides_minor(self):
        # Deleting the whole map makes {kind: b} match both branches.
        # Reverse the alternatives too, so surviving branch identity matters.
        for surface in ("inputSchema", "outputSchema"):
            with self.subTest(surface=surface):
                tools = self.repo.mcp()
                tools[0][surface] = {"type": "object", "oneOf": [
                    {"type": "object", "required": ["kind"],
                     "properties": {"kind": {"enum": ["a"]}}},
                    {"type": "object", "required": ["kind"],
                     "properties": {"kind": {"enum": ["b"]}}}]}
                self.repo.write_mcp(tools)
                self.repo.commit("chore: prepare properties fixture [ORB-64]")
                self.repo.git("tag", "-f", "v0.35.0")
                del tools[0][surface]["oneOf"][0]["properties"]
                tools[0][surface]["oneOf"].reverse()
                self.repo.write_mcp(tools)
                self.repo.commit("fix: remove branch properties [ORB-65]")
                report = self.report("--offline", "--range", "v0.35.0..HEAD")
                self.assertEqual(report["bump"], "minor", report)
                self.assertTrue(any(kind == "mcp-schema" and "properties" in detail
                                    for _, kind, detail in self.signals(report)), report)

    def test_removing_root_properties_keyword_stays_additive(self):
        tools = self.repo.mcp()
        tools[0]["inputSchema"] = {"type": "object", "properties": {
            "kind": {"enum": ["a"]}}, "required": ["kind"]}
        self.repo.write_mcp(tools)
        self.repo.commit("chore: prepare root properties fixture [ORB-64]")
        self.repo.git("tag", "-f", "v0.35.0")
        del tools[0]["inputSchema"]["properties"]
        self.repo.write_mcp(tools)
        self.repo.commit("fix: relax root properties [ORB-65]")
        report = self.report("--offline", "--range", "v0.35.0..HEAD")
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")

    def test_removing_root_enum_constraint_stays_additive(self):
        tools = self.repo.mcp()
        tools[0]["inputSchema"] = {"type": "object"}
        tools[0]["outputSchema"] = {"type": "string", "enum": ["a"]}
        self.repo.write_mcp(tools)
        self.repo.commit("chore: prepare root enum fixture [ORB-64]")
        self.repo.git("tag", "-f", "v0.35.0")

        del tools[0]["outputSchema"]["enum"]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Remove root enum constraint [ORB-65]")

        report = self.report("--range", "v0.35.0..HEAD")
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["next_version"], "0.35.1")

    def test_numeric_enum_representation_change_is_not_a_removal(self):
        tools = self.repo.mcp()
        tools[0]["inputSchema"]["properties"]["level"] = {
            "enum": [1, [2, {"depth": 3}], "full"]}
        tools[0]["inputSchema"]["properties"]["flag"] = {"enum": [True]}
        self.repo.write_mcp(tools)
        self.repo.commit("chore: prepare numeric enum fixture [ORB-64]")
        self.repo.git("tag", "-f", "v0.35.0")

        tools[0]["inputSchema"]["properties"]["level"]["enum"] = [
            1.0, [2.0, {"depth": 3.0}], "full"]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Rewrite numeric enums [ORB-65]")
        report = self.report("--range", "v0.35.0..HEAD")
        self.assertEqual(report["signals"], [], report)
        self.assertEqual(report["bump"], "patch")

        # A real removal and a boolean-to-number change are still breaking.
        tools[0]["inputSchema"]["properties"]["level"]["enum"] = [
            [2.0, {"depth": 3.0}], "full"]
        tools[0]["inputSchema"]["properties"]["flag"]["enum"] = [1]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Remove numeric enum values [ORB-66]")
        report = self.report("--range", "v0.35.0..HEAD")
        details = {detail for _, _, detail in self.signals(report)}
        self.assertIn("`orbit_task_show` `inputSchema.level` enum value 1 removed", details)
        self.assertIn("`orbit_task_show` `inputSchema.flag` enum value true removed", details)
        self.assertEqual(report["bump"], "minor")

    def test_oneof_overlap_check_respects_json_schema_instance_semantics(self):
        cases = (
            (
                "integer is a number",
                {"type": "object", "properties": {"value": {"type": "integer"}},
                 "required": ["value"]},
                {"type": "object", "properties": {"value": {"type": "number"}},
                 "required": ["value"]},
            ),
            (
                "const matching an integer type still overlaps",
                {"type": "object", "properties": {"value": {"type": "integer"}},
                 "required": ["value"]},
                {"type": "object", "properties": {"value": {"const": 42}},
                 "required": ["value"]},
            ),
            (
                "integral numeric const matches an existing number type",
                {"type": "object", "properties": {"value": {"const": 42.0}},
                 "required": ["value"]},
                {"type": "object", "properties": {"value": {"type": "number"}},
                 "required": ["value"]},
            ),
            (
                "JSON numeric enum values compare mathematically",
                {"type": "object", "properties": {"value": {"enum": [1]}},
                 "required": ["value"]},
                {"type": "object", "properties": {"value": {"enum": [1.0]}},
                 "required": ["value"]},
            ),
            (
                "JSON numeric const values compare mathematically",
                {"type": "object", "properties": {"value": {"const": 1}},
                 "required": ["value"]},
                {"type": "object", "properties": {"value": {"const": 1.0}},
                 "required": ["value"]},
            ),
            (
                "optional conflicting property can be omitted",
                {"type": "object", "properties": {"value": {"type": "string"}}},
                {"type": "object", "properties": {"value": {"type": "number"}}},
            ),
            (
                "object keywords do not constrain scalar instances",
                {"properties": {}, "additionalProperties": False},
                {"required": ["value"]},
            ),
            (
                "patternProperties can admit a required property",
                {"type": "object", "properties": {},
                 "patternProperties": {"^value$": {"type": "string"}},
                 "additionalProperties": False},
                {"type": "object", "required": ["value"]},
            ),
        )
        for label, old_branch, inserted_branch in cases:
            with self.subTest(label=label):
                tools = self.repo.mcp()
                schema = tools[0]["inputSchema"]
                schema.pop("anyOf", None)
                schema.pop("oneOf", None)
                schema["oneOf"] = [old_branch]
                self.repo.write_mcp(tools)
                self.repo.commit("feat: Add oneOf branch [ORB-72] (#1)")
                self.repo.git("tag", "-f", "v0.35.0")

                schema["oneOf"].append(inserted_branch)
                self.repo.write_mcp(tools)
                self.repo.commit("feat: Add overlapping oneOf branch [ORB-73] (#2)")

                report = self.report("--range", "v0.35.0..HEAD")
                self.assertEqual(self.signals(report), {
                    ("ORB-73", "mcp-schema",
                     "`orbit_task_show` `inputSchema{oneOf1}` oneOf alternative "
                     "overlaps an existing alternative"),
                })
                self.assertEqual(report["bump"], "minor")
                self.assertEqual(report["next_version"], "0.36.0")

    def test_disjoint_inserted_oneof_alternative_is_additive(self):
        # The new branch requires mode=compact while the old one requires
        # mode=full: no instance matches both, so every formerly valid input
        # still matches exactly one branch.
        tools = self.repo.mcp()
        schema = tools[0]["inputSchema"]
        schema.pop("anyOf", None)
        schema.pop("oneOf", None)
        schema["oneOf"] = [{
            "type": "object",
            "properties": {"mode": {"type": "string", "enum": ["full"]}},
            "required": ["mode"],
        }]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add oneOf alternative [ORB-66] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")

        schema["oneOf"].append({
            "type": "object",
            "properties": {"mode": {"type": "string", "enum": ["compact"]}},
            "required": ["mode"],
        })
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Append disjoint oneOf alternative [ORB-67] (#2)")

        report = self.report("--range", "v0.35.0..HEAD")
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["next_version"], "0.35.1")

    def test_type_disjoint_const_oneof_alternative_is_additive(self):
        tools = self.repo.mcp()
        schema = tools[0]["inputSchema"]
        schema.pop("anyOf", None)
        schema.pop("oneOf", None)
        schema["type"] = "object"
        schema["properties"] = {"value": {"oneOf": [{"type": "string"}]}}
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add string oneOf branch [ORB-72] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")

        schema["properties"]["value"]["oneOf"].append({"const": 42})
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Append const oneOf branch [ORB-73] (#2)")

        report = self.report("--range", "v0.35.0..HEAD")
        with self.subTest(orientation="new const beside existing string"):
            self.assertEqual(
                (report["bump"], report["next_version"], self.signals(report)),
                ("patch", "0.35.1", set()),
            )

        tools = self.repo.mcp()
        schema = tools[0]["inputSchema"]
        schema["properties"]["value"]["oneOf"] = [{"const": 42}]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Set const oneOf baseline [ORB-74] (#3)")
        self.repo.git("tag", "-f", "v0.35.0")

        schema["properties"]["value"]["oneOf"].insert(0, {"type": "string"})
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Insert string oneOf branch [ORB-75] (#4)")

        report = self.report("--range", "v0.35.0..HEAD")
        with self.subTest(orientation="new string beside existing const"):
            self.assertEqual(
                (report["bump"], report["next_version"], self.signals(report)),
                ("patch", "0.35.1", set()),
            )

    def test_removed_input_mcp_alternative_decides_minor(self):
        # Removing the branch that accepted mode-only requests rejects those
        # requests afterwards, for both keywords (ORB-19558).
        for keyword in ("anyOf", "oneOf"):
            with self.subTest(keyword=keyword):
                tools = self.repo.mcp()
                schema = tools[0]["inputSchema"]
                schema.pop("anyOf", None)
                schema.pop("oneOf", None)
                schema[keyword] = [
                    {"properties": {"view": {"type": "string"}}, "required": ["view"]},
                    {"properties": {"mode": {"type": "string"}}, "required": ["mode"]},
                ]
                self.repo.write_mcp(tools)
                self.repo.commit(f"feat: Add {keyword} alternatives [ORB-68] (#1)")
                self.repo.git("tag", "-f", "v0.35.0")

                del schema[keyword][1]
                self.repo.write_mcp(tools)
                self.repo.commit(f"feat: Remove {keyword} mode alternative [ORB-69] (#2)")

                report = self.report("--range", "v0.35.0..HEAD")
                self.assertEqual(self.signals(report), {
                    ("ORB-69", "mcp-schema",
                     f"`orbit_task_show` `inputSchema{{{keyword}1}}` {keyword} "
                     "alternative removed"),
                })
                self.assertEqual(report["bump"], "minor")
                self.assertEqual(report["next_version"], "0.36.0")

    def _set_attention_kind_schema(self):
        tools = self.repo.mcp()
        tools[0]["inputSchema"] = {
            "type": "object",
            "properties": {
                "id": {"type": "string"},
                "kind": {"anyOf": [
                    {"type": "string", "enum": ["a", "b"]},
                    {"type": "array",
                     "items": {"type": "string", "enum": ["a", "b"]}},
                ]},
            },
            "required": ["id"],
        }
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add kind anyOf enum [ORB-70] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")
        return tools

    def test_anyof_input_enum_widening_is_additive(self):
        # Gaining enum values in both anyOf branches (direct and items)
        # accepts everything accepted before (ORB-21674).
        tools = self._set_attention_kind_schema()
        kind = tools[0]["inputSchema"]["properties"]["kind"]["anyOf"]
        kind[0]["enum"].append("c")
        kind[1]["items"]["enum"].append("c")
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Widen kind enum [ORB-71] (#2)")
        report = self.report("--range", "v0.35.0..HEAD")
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["next_version"], "0.35.1")

    def test_anyof_input_enum_narrowing_decides_minor(self):
        tools = self._set_attention_kind_schema()
        kind = tools[0]["inputSchema"]["properties"]["kind"]["anyOf"]
        kind[0]["enum"].remove("b")
        kind[1]["items"]["enum"].remove("b")
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Narrow kind enum [ORB-72] (#2)")
        report = self.report("--range", "v0.35.0..HEAD")
        self.assertEqual(self.signals(report), {
            ("ORB-72", "mcp-schema",
             "`orbit_task_show` `inputSchema.kind{anyOf0}` enum value \"b\" removed"),
            ("ORB-72", "mcp-schema",
             "`orbit_task_show` `inputSchema.kind{anyOf1}[items]` enum value \"b\" removed"),
        })
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["next_version"], "0.36.0")

    def test_removing_entire_input_mcp_applicator_is_additive(self):
        # Both formerly accepted {id, view} inputs remain accepted; deleting
        # the constraint also admits {id}-only inputs.
        for keyword in ("anyOf", "oneOf"):
            with self.subTest(keyword=keyword):
                tools = self.repo.mcp()
                schema = tools[0]["inputSchema"]
                schema[keyword] = [{"required": ["view"]}]
                self.repo.write_mcp(tools)
                self.repo.commit(f"feat: Require view through {keyword} [ORB-76] (#1)")
                self.repo.git("tag", "-f", "v0.35.0")

                del schema[keyword]
                self.repo.write_mcp(tools)
                self.repo.commit(f"feat: Remove whole {keyword} constraint [ORB-77] (#2)")

                report = self.report("--range", "v0.35.0..HEAD")
                self.assertEqual(report["signals"], [])
                self.assertEqual(report["bump"], "patch")
                self.assertEqual(report["next_version"], "0.35.1")

    def test_removing_whole_applicator_with_surviving_sibling_is_additive(self):
        # Deleting a whole keyword relaxes the schema when the sibling keyword
        # still constrains the same location (ORB-19578).
        for keep, delete in (("anyOf", "oneOf"), ("oneOf", "anyOf")):
            with self.subTest(keep=keep, delete=delete):
                tools = self.repo.mcp()
                schema = tools[0]["inputSchema"]
                schema.pop("anyOf", None)
                schema.pop("oneOf", None)
                schema["anyOf"] = [{"required": ["view"]}]
                schema["oneOf"] = [{"required": ["mode"]}]
                self.repo.write_mcp(tools)
                self.repo.commit("feat: Add co-located applicators [ORB-82] (#1)")
                self.repo.git("tag", "-f", "v0.35.0")

                del schema[delete]
                self.repo.write_mcp(tools)
                self.repo.commit(f"feat: Remove whole {delete} with {keep} surviving [ORB-83] (#2)")

                report = self.report("--range", "v0.35.0..HEAD")
                self.assertEqual(report["signals"], [])
                self.assertEqual(report["bump"], "patch")
                self.assertEqual(report["next_version"], "0.35.1")

    def test_relaxing_branch_inside_outer_oneof_decides_minor(self):
        # Widening one outer oneOf branch can steal the unique match from
        # the other branch: {id, view, fields} matched only the second
        # branch before the inner oneOf is removed (and {id, mode, fields}
        # likewise for the inner anyOf), and matches both afterwards.
        for delete in ("oneOf", "anyOf"):
            with self.subTest(delete=delete):
                tools = self.repo.mcp()
                schema = tools[0]["inputSchema"]
                schema.pop("anyOf", None)
                schema.pop("oneOf", None)
                schema["properties"]["mode"] = {"type": "string"}
                schema["oneOf"] = [
                    {"anyOf": [{"required": ["view"]}],
                     "oneOf": [{"required": ["mode"]}]},
                    {"required": ["fields"]},
                ]
                self.repo.write_mcp(tools)
                self.repo.commit("feat: Add outer oneOf applicators [ORB-84] (#1)")
                self.repo.git("tag", "-f", "v0.35.0")

                del schema["oneOf"][0][delete]
                self.repo.write_mcp(tools)
                self.repo.commit(f"feat: Remove inner {delete} under outer oneOf [ORB-85] (#2)")

                report = self.report("--range", "v0.35.0..HEAD")
                self.assertEqual(self.signals(report), {
                    ("ORB-85", "mcp-schema",
                     f"`orbit_task_show` `inputSchema{{oneOf0}}{{{delete}0}}` "
                     f"{delete} alternative removed"),
                })
                self.assertEqual(report["bump"], "minor")
                self.assertEqual(report["next_version"], "0.36.0")

    def test_removing_only_inner_applicator_inside_outer_oneof_decides_minor(self):
        # The relaxed branch accepts everything afterwards, so an input
        # matching only the sibling outer branch now matches both.
        for delete in ("oneOf", "anyOf"):
            with self.subTest(delete=delete):
                tools = self.repo.mcp()
                schema = tools[0]["inputSchema"]
                schema.pop("anyOf", None)
                schema.pop("oneOf", None)
                schema["properties"]["mode"] = {"type": "string"}
                schema["oneOf"] = [
                    {delete: [{"required": ["mode"]}]},
                    {"required": ["fields"]},
                ]
                self.repo.write_mcp(tools)
                self.repo.commit(f"feat: Add sole inner {delete} under outer oneOf [ORB-86] (#1)")
                self.repo.git("tag", "-f", "v0.35.0")

                del schema["oneOf"][0][delete]
                self.repo.write_mcp(tools)
                self.repo.commit(f"feat: Remove sole inner {delete} under outer oneOf [ORB-87] (#2)")

                report = self.report("--range", "v0.35.0..HEAD")
                self.assertEqual(self.signals(report), {
                    ("ORB-87", "mcp-schema",
                     f"`orbit_task_show` `inputSchema{{oneOf0}}{{{delete}0}}` "
                     f"{delete} alternative removed"),
                })
                self.assertEqual(report["bump"], "minor")
                self.assertEqual(report["next_version"], "0.36.0")

    def test_relaxing_output_branch_inside_outer_oneof_decides_minor(self):
        # Output contracts share the comparison, so the same relaxation
        # under an outer oneOf is reported there too.
        tools = self.repo.mcp()
        tools[0]["outputSchema"] = {
            "type": "object",
            "properties": {
                "view": {"type": "string"},
                "mode": {"type": "string"},
                "fields": {"type": "array", "items": {"type": "string"}},
            },
            "oneOf": [
                {"anyOf": [{"required": ["view"]}],
                 "oneOf": [{"required": ["mode"]}]},
                {"required": ["fields"]},
            ],
        }
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add outer output oneOf applicators [ORB-88] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")

        del tools[0]["outputSchema"]["oneOf"][0]["oneOf"]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Remove inner output oneOf under outer oneOf [ORB-89] (#2)")

        report = self.report("--range", "v0.35.0..HEAD")
        self.assertEqual(self.signals(report), {
            ("ORB-89", "mcp-schema",
             "`orbit_task_show` `outputSchema{oneOf0}{oneOf0}` oneOf "
             "alternative removed"),
        })
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["next_version"], "0.36.0")

    def _write_independent_anyof_pair(self, members):
        tools = self.repo.mcp()
        tools[0]["inputSchema"] = {"allOf": members}
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Prepare independent anyOf members [ORB-92] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")
        return tools

    def test_independent_anyof_sibling_under_allof_decides_by_direction(self):
        # Each allOf member is its own conjunct, so a surviving anyOf at the
        # same instance location is not the deleted sibling's counterpart.
        first = {"anyOf": [{"type": "string"}, {"type": "boolean"}]}
        second = {"anyOf": [{"type": "string"}, {"type": "integer"}]}
        tools = self._write_independent_anyof_pair([first, second])
        tools[0]["inputSchema"]["allOf"] = [first]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Drop the second anyOf member [ORB-93] (#2)")
        report = self.report()
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")

        self.repo.git("tag", "-f", "v0.35.0")
        tools[0]["inputSchema"]["allOf"] = [first, second]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add the second anyOf member [ORB-94] (#3)")
        report = self.report()
        self.assertEqual(self.signals(report), {
            ("ORB-94", "mcp-schema", "`orbit_task_show` `inputSchema` anyOf constraint added")})
        self.assertEqual(report["bump"], "minor")

    def test_branch_removed_from_independent_anyof_sibling_decides_minor(self):
        first = {"anyOf": [{"type": "string"}, {"type": "boolean"}]}
        second = {"anyOf": [{"type": "string"}, {"type": "integer"}]}
        tools = self._write_independent_anyof_pair([first, second])
        tools[0]["inputSchema"]["allOf"] = [first, {"anyOf": [{"type": "string"}]}]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Narrow the second anyOf member [ORB-93] (#2)")
        report = self.report()
        self.assertEqual(self.signals(report), {
            ("ORB-93", "mcp-schema",
             "`orbit_task_show` `inputSchema{allOf1}{anyOf1}` anyOf alternative removed")})
        self.assertEqual(report["bump"], "minor")

    def test_reordering_independent_anyof_members_stays_patch(self):
        first = {"anyOf": [{"type": "string"}, {"type": "boolean"}]}
        second = {"anyOf": [{"type": "string"}, {"type": "integer"}]}
        tools = self._write_independent_anyof_pair([first, second])
        tools[0]["inputSchema"]["allOf"] = [second, first]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Reorder anyOf members [ORB-93] (#2)")
        report = self.report()
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")

    def test_wrapping_bare_anyof_into_allof_with_sibling_decides_minor(self):
        # Wrapping a bare anyOf into allOf alongside a new independent sibling
        # rejects values the original anyOf accepted (such as true/false).
        first = {"anyOf": [{"type": "string"}, {"type": "boolean"}]}
        second = {"anyOf": [{"type": "string"}, {"type": "integer"}]}
        for order, members in (("wrapped first", [first, second]),
                               ("sibling first", [second, first])):
            with self.subTest(order=order):
                tools = self.repo.mcp()
                tools[0]["inputSchema"] = first
                self.repo.write_mcp(tools)
                self.repo.commit("feat: Prepare bare anyOf [ORB-95] (#1)")
                self.repo.git("tag", "-f", "v0.35.0")

                tools[0]["inputSchema"] = {"allOf": members}
                self.repo.write_mcp(tools)
                self.repo.commit("feat: Wrap anyOf into allOf with sibling [ORB-96] (#2)")
                report = self.report()
                self.assertEqual(self.signals(report), {
                    ("ORB-96", "mcp-schema",
                     "`orbit_task_show` `inputSchema` anyOf constraint added")})
                self.assertEqual(report["bump"], "minor")

        # Unwrapping back to the single bare anyOf relaxes the schema (patch),
        # while unwrapping and dropping an alternative still decides minor.
        self.repo.git("tag", "-f", "v0.35.0")
        tools[0]["inputSchema"] = first
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Unwrap allOf back to bare anyOf [ORB-97] (#3)")
        unwrapped = self.report()
        self.assertEqual(unwrapped["signals"], [])
        self.assertEqual(unwrapped["bump"], "patch")

        tools = self._write_independent_anyof_pair([first, second])
        tools[0]["inputSchema"] = {"anyOf": [{"type": "boolean"}]}
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Unwrap and narrow surviving anyOf [ORB-98] (#4)")
        narrowed = self.report()
        self.assertEqual(self.signals(narrowed), {
            ("ORB-98", "mcp-schema",
             "`orbit_task_show` `inputSchema{allOf0}{anyOf0}` anyOf alternative removed")})
        self.assertEqual(narrowed["bump"], "minor")

        # Replacing one allOf sibling with a new oneOf must not suppress both.
        tools = self._write_independent_anyof_pair([first, second])
        tools[0]["inputSchema"]["allOf"] = [first, {"oneOf": [{"type": "integer"}]}]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Replace second anyOf member with oneOf [ORB-99] (#5)")
        replaced = self.report()
        self.assertEqual(replaced["bump"], "minor")
        self.assertEqual([(s["task"], s["signal"]) for s in replaced["signals"]][:1],
                         [("ORB-99", "mcp-schema")])

    def test_removing_nested_input_mcp_applicator_is_additive(self):
        tools = self.repo.mcp()
        options = {
            "type": "object",
            "properties": {"view": {"type": "string"}},
            "anyOf": [{"required": ["view"]}],
        }
        tools[0]["inputSchema"]["properties"]["options"] = options
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add nested anyOf constraint [ORB-78] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")

        del options["anyOf"]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Remove nested anyOf constraint [ORB-79] (#2)")

        report = self.report("--range", "v0.35.0..HEAD")
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["next_version"], "0.35.1")

    def test_replacing_input_mcp_applicator_still_reports_removed_branches(self):
        tools = self.repo.mcp()
        schema = tools[0]["inputSchema"]
        schema["properties"]["mode"] = {"type": "string"}
        schema["anyOf"] = [{"required": ["view"]}, {"required": ["mode"]}]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add anyOf input constraints [ORB-80] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")

        schema["oneOf"] = schema.pop("anyOf")
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Replace anyOf with oneOf [ORB-81] (#2)")

        report = self.report("--range", "v0.35.0..HEAD")
        self.assertEqual(self.signals(report), {
            ("ORB-81", "mcp-schema",
             "`orbit_task_show` `inputSchema{anyOf0}` anyOf alternative removed"),
            ("ORB-81", "mcp-schema",
             "`orbit_task_show` `inputSchema{anyOf1}` anyOf alternative removed"),
        })
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["next_version"], "0.36.0")

    def test_removed_output_mcp_alternative_decides_minor(self):
        # Output contracts get the same removal signal as input contracts.
        for keyword in ("anyOf", "oneOf"):
            with self.subTest(keyword=keyword):
                tools = self.repo.mcp()
                tools[0]["outputSchema"] = {
                    "type": "object",
                    "properties": {"ok": {"type": "string"}},
                    keyword: [
                        {"properties": {"view": {"type": "string"}},
                         "required": ["view"]},
                        {"properties": {"mode": {"type": "string"}},
                         "required": ["mode"]},
                    ],
                }
                self.repo.write_mcp(tools)
                self.repo.commit(f"feat: Add output {keyword} alternatives [ORB-70] (#1)")
                self.repo.git("tag", "-f", "v0.35.0")

                del tools[0]["outputSchema"][keyword][0]
                self.repo.write_mcp(tools)
                self.repo.commit(f"feat: Remove output {keyword} view alternative [ORB-71] (#2)")

                report = self.report("--range", "v0.35.0..HEAD")
                self.assertEqual(self.signals(report), {
                    ("ORB-71", "mcp-schema",
                     f"`orbit_task_show` `outputSchema{{{keyword}0}}` {keyword} "
                     "alternative removed"),
                })
                self.assertEqual(report["bump"], "minor")
                self.assertEqual(report["next_version"], "0.36.0")

    def test_existing_mcp_alternative_tightening_decides_minor(self):
        for keyword in ("anyOf", "oneOf"):
            with self.subTest(keyword=keyword):
                tools = self.repo.mcp()
                schema = tools[0]["inputSchema"]
                schema["properties"]["mode"] = {"type": "string"}
                schema.pop("anyOf", None)
                schema.pop("oneOf", None)
                schema[keyword] = [{"required": ["view"]}, {"required": ["mode"]}]
                self.repo.write_mcp(tools)
                self.repo.commit(f"feat: Add {keyword} alternatives [ORB-55] (#1)")
                self.repo.git("tag", "-f", "v0.35.0")

                schema[keyword].append({"required": ["fields"]})
                self.repo.write_mcp(tools)
                self.repo.commit(f"feat: Append {keyword} alternative [ORB-56] (#2)")

                additive = self.report()
                if keyword == "anyOf":
                    self.assertEqual(additive["signals"], [])
                    self.assertEqual(additive["bump"], "patch")
                    self.assertEqual(additive["next_version"], "0.35.1")
                else:
                    # oneOf demands exactly one match, so the appended
                    # required(fields) branch steals the single match from
                    # {"view", "fields"} inputs (ORB-19558).
                    self.assertEqual(self.signals(additive), {
                        ("ORB-56", "mcp-schema",
                         "`orbit_task_show` `inputSchema{oneOf2}` oneOf alternative "
                         "overlaps an existing alternative"),
                    })
                    self.assertEqual(additive["bump"], "minor")
                    self.assertEqual(additive["next_version"], "0.36.0")

                schema[keyword][0]["required"].append("mode")
                self.repo.write_mcp(tools)
                self.repo.commit(f"feat: Tighten {keyword} alternative [ORB-57] (#3)")

                report = self.report()
                expected = {
                    ("ORB-57", "mcp-schema",
                     f"`orbit_task_show` property `inputSchema{{{keyword}0}}.mode` newly required"),
                }
                if keyword == "oneOf":
                    expected.add(
                        ("ORB-56", "mcp-schema",
                         "`orbit_task_show` `inputSchema{oneOf2}` oneOf alternative "
                         "overlaps an existing alternative"))
                self.assertEqual(self.signals(report), expected)
                self.assertEqual(report["bump"], "minor")
                self.assertEqual(report["next_version"], "0.36.0")

    def test_edited_mcp_alternative_removals_are_reported(self):
        # Each edited branch keeps no required name and changes its shape, so
        # exact, required-name and same-shape pairing all miss it. The property
        # names it still shares with its old branch pair them.
        cases = (
            (
                # Optional `c` removed from the edited branch.
                {"properties": {"b": {"type": "string"}, "c": {"type": "string"}}},
                {"properties": {"b": {"type": "string"}}},
                ["property `inputSchema{anyOf1}.c` removed or renamed"],
            ),
            (
                # Required `b` removed and `c` made required in the edited branch.
                {"properties": {"b": {"type": "string"}, "c": {"type": "string"}},
                 "required": ["b"]},
                {"properties": {"c": {"type": "string"}}, "required": ["c"]},
                ["property `inputSchema{anyOf1}.b` removed or renamed",
                 "property `inputSchema{anyOf1}.c` newly required"],
            ),
        )
        for keyword in ("anyOf", "oneOf"):
            for old_branch, new_branch, details in cases:
                with self.subTest(keyword=keyword, details=details):
                    tools = self.repo.mcp()
                    schema = tools[0]["inputSchema"]
                    schema.pop("anyOf", None)
                    schema.pop("oneOf", None)
                    schema[keyword] = [{"properties": {"a": {"type": "string"}}}, old_branch]
                    self.repo.write_mcp(tools)
                    self.repo.commit(f"feat: Add {keyword} alternatives [ORB-60] (#1)")
                    self.repo.git("tag", "-f", "v0.35.0")

                    schema[keyword][1] = new_branch
                    self.repo.write_mcp(tools)
                    self.repo.commit(f"feat: Edit {keyword} alternative [ORB-61] (#2)")

                    report = self.report()
                    # Details are written for anyOf; oneOf paths differ only by keyword.
                    self.assertEqual(self.signals(report), {
                        ("ORB-61", "mcp-schema",
                         f"`orbit_task_show` {detail.replace('anyOf', keyword)}")
                        for detail in details
                    })
                    self.assertEqual(report["bump"], "minor")
                    self.assertEqual(report["next_version"], "0.36.0")

    def test_zero_shared_edited_mcp_alternative_changes_are_reported(self):
        # Drive the public CLI over a fixture repo (like sibling cases), so
        # CLI wiring and rev handling for zero-shared-name edits are exercised.
        cases = (
            (
                {"properties": {"b": {"type": "string"}, "c": {"type": "string"}}},
                {"properties": {"x": {"type": "string"}}},
                [("b", "removed or renamed"), ("c", "removed or renamed")],
            ),
            (
                {"properties": {"b": {"type": "string"}}, "required": ["b"]},
                {"properties": {"x": {"type": "string"}}, "required": ["x"]},
                [("b", "removed or renamed"), ("x", "newly required")],
            ),
        )
        unchanged = {"properties": {"a": {"type": "string"}}}
        counter = 0
        for keyword in ("anyOf", "oneOf"):
            for old_branch, new_branch, changes in cases:
                for reordered in (False, True):
                    with self.subTest(keyword=keyword, changes=changes, reordered=reordered):
                        counter += 1
                        self.repo = FixtureRepo(Path(self.tmp.name) / f"zero-shared-{counter}")
                        tools = self.repo.mcp()
                        schema = tools[0]["inputSchema"]
                        schema.pop("anyOf", None)
                        schema.pop("oneOf", None)
                        schema[keyword] = [unchanged, old_branch]
                        self.repo.write_mcp(tools)
                        self.repo.commit(f"feat: Add {keyword} alternatives [ORB-60] (#1)")
                        self.repo.git("tag", "-f", "v0.35.0")
                        schema[keyword] = ([new_branch, unchanged] if reordered
                                           else [unchanged, new_branch])
                        self.repo.write_mcp(tools)
                        self.repo.commit(f"feat: Edit {keyword} alternative [ORB-61] (#2)")
                        report = self.report()
                        self.assertEqual(self.signals(report), {
                            ("ORB-61", "mcp-schema",
                             f"`orbit_task_show` property `inputSchema{{{keyword}1}}.{prop}` {change}")
                            for prop, change in changes
                        })
                        self.assertEqual(report["bump"], "minor")
                        self.assertEqual(report["next_version"], "0.36.0")

    def test_reordered_edited_mcp_alternative_removal_is_reported(self):
        tools = self.repo.mcp()
        schema = tools[0]["inputSchema"]
        schema["anyOf"] = [{"properties": {"a": {"type": "string"}}},
                           {"properties": {"b": {"type": "string"}, "c": {"type": "string"}}}]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add anyOf alternatives [ORB-62] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")

        # The edited branch moves ahead of the unchanged one. Its old and new
        # positions differ, so each branch's path must be translated on its own.
        schema["anyOf"] = [{"properties": {"b": {"type": "string"}}},
                           {"properties": {"a": {"type": "string"}}}]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Reorder and edit anyOf alternatives [ORB-63] (#2)")

        report = self.report()
        self.assertEqual(self.signals(report), {
            ("ORB-63", "mcp-schema",
             "`orbit_task_show` property `inputSchema{anyOf1}.c` removed or renamed"),
        })
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["next_version"], "0.36.0")

    def test_reordered_tightened_mcp_alternative_reports_required_property(self):
        tools = self.repo.mcp()
        schema = tools[0]["inputSchema"]
        schema["anyOf"] = [{"properties": {"a": {"type": "string"}}},
                           {"properties": {"b": {"type": "string"},
                                            "c": {"type": "string"}}}]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add anyOf alternatives [ORB-64] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")

        schema["anyOf"] = [
            {"properties": {"b": {"type": "string"}, "c": {"type": "string"}},
             "required": ["c"]},
            {"properties": {"a": {"type": "string"}}},
        ]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Reorder and tighten anyOf alternative [ORB-65] (#2)")

        report = self.report()
        self.assertEqual(self.signals(report), {
            ("ORB-65", "mcp-schema",
             "`orbit_task_show` property `inputSchema{anyOf1}.c` newly required"),
        })
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["next_version"], "0.36.0")

    def test_existing_boolean_schema_property_gaining_required_child_decides_minor(self):
        tools = self.repo.mcp()
        tools[0]["inputSchema"]["properties"]["options"] = True
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add task options [ORB-53] (#1)")

        tools = self.repo.mcp()
        tools[0]["inputSchema"]["properties"]["options"] = {
            "type": "object",
            "properties": {"mode": {"type": "string"}},
            "required": ["mode"],
        }
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Require option mode [ORB-54] (#2)")

        report = self.report()
        mcp = {(s["task"], s["signal"]) for s in report["signals"]}
        self.assertIn(("ORB-54", "mcp-schema"), mcp)
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(report["next_version"], "0.36.0")

    def test_false_boolean_schema_property_gaining_required_child_decides_patch(self):
        # `false` accepts nothing, so relaxing it to an object that requires
        # a child only admits input (ORB-19333 recorded both booleans).
        tools = self.repo.mcp()
        tools[0]["inputSchema"]["properties"]["extra"] = False
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Add extra guard [ORB-60] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")

        tools = self.repo.mcp()
        tools[0]["inputSchema"]["properties"]["extra"] = {
            "type": "object",
            "properties": {"m": {"type": "string"}},
            "required": ["m"],
        }
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Relax extra guard [ORB-61] (#2)")

        # Start the report after the tightening so it covers only the relaxation.
        report = self.report()
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["next_version"], "0.35.1")

    def test_property_tightened_to_false_decides_minor(self):
        # Witness: {"value": "previously valid"} is accepted before and
        # rejected after the property schema becomes `false`.
        before = {"type": "object", "required": ["value"],
                  "properties": {"value": {"type": "string"}}}
        after = {"type": "object", "required": ["value"],
                 "properties": {"value": False}}
        witness = {"value": "previously valid"}
        self.assertTrue(schema_accepts_instance(before, witness))
        self.assertFalse(schema_accepts_instance(after, witness))
        tools = self.repo.mcp()
        tools[0]["inputSchema"] = before
        self.repo.write_mcp(tools)
        self.repo.commit("chore: prepare string property fixture [ORB-64]")
        self.repo.git("tag", "-f", "v0.35.0")

        tools[0]["inputSchema"] = after
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Forbid value property [ORB-65]")
        report = self.report()
        self.assertEqual(report["bump"], "minor")
        self.assertEqual(self.signals(report), {
            ("ORB-65", "mcp-schema",
             "`orbit_task_show` `inputSchema.value` schema tightened to false"),
        })

    def test_false_additional_properties_gaining_required_child_decides_patch(self):
        # As above: no request with extra properties was valid under
        # `false`, so requiring a child of the relaxed object is additive.
        tools = self.repo.mcp()
        tools[0]["inputSchema"]["additionalProperties"] = False
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Forbid extra properties [ORB-62] (#1)")
        self.repo.git("tag", "-f", "v0.35.0")

        tools = self.repo.mcp()
        tools[0]["inputSchema"]["additionalProperties"] = {
            "type": "object",
            "properties": {"x": {"type": "string"}},
            "required": ["x"],
        }
        self.repo.write_mcp(tools)
        self.repo.commit("feat: Relax extra properties [ORB-63] (#2)")

        # Start the report after forbidding extra properties, leaving only the relaxation.
        report = self.report()
        self.assertEqual(report["signals"], [])
        self.assertEqual(report["bump"], "patch")
        self.assertEqual(report["next_version"], "0.35.1")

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
        self.repo.write_mcp(tools)
        self.repo.commit("feat: drop tool [ORB-44] (#5)")
        tools = self.repo.mcp()
        schema = tools[0]["inputSchema"]
        del schema["properties"]["fields"]
        schema["properties"]["view"]["enum"] = ["full"]
        schema["properties"]["id"]["type"] = "integer"
        schema["properties"]["limit"] = {"type": "integer"}
        schema["required"] = ["id", "limit"]
        self.repo.write_mcp(tools)
        self.repo.commit("feat: reshape task show [ORB-45] (#6)")
        self.repo.replace(TYPES, "    Task { id: String },", "    Task { id: String, workspace: String },")
        self.repo.replace(TYPES, "        sha: String,\n", "        sha: String,\n        repo: String,\n")
        self.repo.commit("feat: relation targets [ORB-46] (#7)")
        self.repo.replace(KEYS, "];", '    ("workflow.old_key", "translated"),\n];')
        self.repo.commit("feat: retire a key [ORB-47] (#8)")
        self.repo.remove(ACTIVITY)
        self.repo.commit("feat: retire sweep [ORB-48] (#9)")

        report = self.report()  # default range: the last vX.Y.Z tag..HEAD
        self.assertEqual(report["range"], "v0.35.0..HEAD")
        self.assertEqual(self.signals(report), {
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
        })
        self.assertEqual(report["bump"], "minor")


if __name__ == "__main__":
    unittest.main()

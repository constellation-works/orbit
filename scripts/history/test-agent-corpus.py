#!/usr/bin/env python3
"""Exercise index generation and append materialization through the script."""
from pathlib import Path
import json
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]


class CorpusFrontmatterRegression(unittest.TestCase):
    def test_compound_type_and_status_are_rejected_in_both_modes(self):
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="corpus-compound-", dir=scratch) as directory:
            repo = Path(directory)
            target = repo / "docs/agents/corpus/guidelines/0001-example.md"
            target.parent.mkdir(parents=True)
            for field, value in (("type", "[guideline]"), ("type", "{x: y}"),
                                 ("status", "[active]"), ("status", "{x: y}")):
                for options in ([], ["--check"]):
                    with self.subTest(field=field, value=value, options=options):
                        kind = value if field == "type" else "guideline"
                        status = value if field == "status" else "active"
                        target.write_text(f"---\ntype: {kind}\nstatus: {status}\n"
                                          "first_seen: 2026-01-01\napplies_to: [agent_implement]\n"
                                          "links: []\n---\n# Example\n## Rule\n## Rationale\n## Escalation\n")
                        result = subprocess.run([sys.executable, str(ROOT / "scripts/history/agent-corpus.py"),
                                                 "--repo-root", str(repo), *options],
                                                capture_output=True, text=True, check=False)
                        self.assertNotEqual(result.returncode, 0)
                        self.assertIn(str(target), result.stderr)
                        self.assertIn("type must match" if field == "type" else "invalid status", result.stderr)
                        self.assertNotIn("Traceback", result.stderr)

    def test_malformed_history_reports_an_error_without_traceback(self):
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="corpus-invalid-", dir=scratch) as directory:
            repo = Path(directory)
            (repo / "docs/agents/corpus").mkdir(parents=True)
            records = repo / "history.json"
            for history in ([None], [{"event": "agent_corpus_append", "by": "system"}],
                            [{"event": "agent_corpus_append", "by": "system", "note": "[]"}]):
                with self.subTest(history=history):
                    records.write_text(json.dumps({"history": history}))
                    result = subprocess.run([sys.executable, str(ROOT / "scripts/history/agent-corpus.py"),
                                             "--repo-root", str(repo), "--records", str(records)],
                                            capture_output=True, text=True, check=False)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("agent-corpus:", result.stderr)
                    self.assertNotIn("Traceback", result.stderr)

    def test_hyphens_inside_a_link_do_not_end_frontmatter(self):
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="corpus-frontmatter-", dir=scratch) as directory:
            repo = Path(directory)
            corpus = repo / "docs/agents/corpus"
            (corpus / "guidelines").mkdir(parents=True)
            (corpus / "guidelines/source-link.md").write_text(
                '---\ntype: guideline\napplies_to: [agent_implement]\nstatus: active\n'
                'links: ["https://example.test/a---b"]\n---\n'
                '# Source link\n\n## Rule\nUse source evidence.\n\n'
                '## Rationale\nLinks are data.\n\n## Escalation\nCheck unreadable sources.\n',
                encoding="utf-8",
            )
            for options in ([], ["--check"]):
                result = subprocess.run(
                    [sys.executable, str(ROOT / "scripts/history/agent-corpus.py"),
                     "--repo-root", str(repo), *options],
                    capture_output=True, text=True, check=False,
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_materialize_appends_under_an_immediately_following_heading(self):
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="corpus-adjacent-", dir=scratch) as directory:
            repo = Path(directory)
            corpus = repo / "docs/agents/corpus"
            target = corpus / "decisions/adjacent-heading.md"
            target.parent.mkdir(parents=True)
            target.write_text(
                "---\n"
                "type: decision\n"
                "applies_to: [agent_implement]\n"
                "status: active\n"
                "links: []\n"
                "---\n"
                "\n"
                "# Adjacent heading\n"
                "\n"
                "## Scope\n"
                "Scope text.\n"
                "\n"
                "## Entries\n"
                "## After\n"
                "After text.\n",
                encoding="utf-8",
            )
            record = {
                "schema_version": 1,
                "id": "adjacent-heading",
                "path": "docs/agents/corpus/decisions/adjacent-heading.md",
                "section": "Entries",
                "entry": {"summary": "adjacent-heading-entry"},
            }
            records = repo / "records.json"
            records.write_text(json.dumps({
                "history": [{
                    "event": "agent_corpus_append",
                    "by": "system",
                    "note": json.dumps(record),
                }],
            }), encoding="utf-8")
            result = subprocess.run(
                [sys.executable, str(ROOT / "scripts/history/agent-corpus.py"),
                 "--repo-root", str(repo), "--records", str(records)],
                capture_output=True, text=True, check=False,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            text = target.read_text(encoding="utf-8")
            heading = text.index("## Entries\n")
            line_end = text.index("\n", heading)
            next_heading = text.index("\n## ", line_end)
            marker = text.index("adjacent-heading-entry")
            self.assertGreater(marker, line_end)
            self.assertLess(marker, next_heading)


    def test_symlinked_index_is_refused_instead_of_written_through(self):
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix="corpus-index-link-", dir=scratch) as directory:
            repo = Path(directory)
            corpus = repo / "docs/agents/corpus"
            (corpus / "guidelines").mkdir(parents=True)
            (corpus / "guidelines/source-link.md").write_text(
                '---\ntype: guideline\napplies_to: [agent_implement]\nstatus: active\n'
                'links: []\n---\n'
                '# Source link\n\n## Rule\nUse source evidence.\n\n'
                '## Rationale\nLinks are data.\n\n## Escalation\nCheck unreadable sources.\n',
                encoding="utf-8",
            )
            outside = repo / "outside.md"
            outside.write_text("outside-original\n", encoding="utf-8")
            (corpus / "INDEX.md").symlink_to(outside)
            result = subprocess.run(
                [sys.executable, str(ROOT / "scripts/history/agent-corpus.py"),
                 "--repo-root", str(repo)],
                capture_output=True, text=True, check=False,
            )
            self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn("symlink refused", result.stderr)
            self.assertEqual(outside.read_text(encoding="utf-8"), "outside-original\n")


class NumberedCorpusRegression(unittest.TestCase):
    def setUp(self):
        scratch = ROOT / ".orbit/tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        directory = tempfile.TemporaryDirectory(prefix="corpus-numbered-", dir=scratch)
        self.addCleanup(directory.cleanup)
        self.repo = Path(directory.name)
        self.corpus = self.repo / "docs/agents/corpus"
        self.index = self.corpus / "INDEX.md"

    def write_document(self, relative, first_seen=None):
        path = self.corpus / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        kind, sections = {
            "decisions": ("decision", ["Scope", "Entries"]),
            "guidelines": ("guideline", ["Rule", "Rationale", "Escalation"]),
        }[path.parent.name]
        date = "" if first_seen is None else f"first_seen: {first_seen}\n"
        path.write_text(
            f"---\ntype: {kind}\napplies_to: [agent_implement]\nstatus: active\n"
            f"links: []\n{date}---\n\n# Fixture\n\n"
            + "\n".join(f"## {section}\n" for section in sections),
            encoding="utf-8",
        )
        return path

    def run_generator(self, *options):
        return subprocess.run(
            [sys.executable, str(ROOT / "scripts/history/agent-corpus.py"),
             "--repo-root", str(self.repo), *options],
            capture_output=True, text=True, check=False,
        )

    def test_legacy_index_bytes_and_numbered_schema(self):
        legacy = self.write_document("guidelines/fixture.md")
        base = self.run_generator()
        self.assertEqual(base.returncode, 0, base.stderr)
        legacy_index = self.index.read_text(encoding="utf-8")
        self.assertEqual(legacy_index, """# Workspace agent corpus

Generated by `scripts/history/agent-corpus.py`; do not edit.

<!-- agent-corpus-schema: 1 -->

| Document | Type | Status | Activities |
| --- | --- | --- | --- |
| [Fixture](guidelines/fixture.md) | guideline | active | agent_implement |

<!-- agent-corpus-row {"applies_to": ["agent_implement"], "links": [], "path": "guidelines/fixture.md", "status": "active", "title": "Fixture", "type": "guideline"} -->
""")
        legacy.unlink()
        self.write_document("guidelines/0001-fixture.md", '"2024-02-29"')
        numbered = self.run_generator()
        self.assertEqual(numbered.returncode, 0, numbered.stderr)
        self.assertEqual(
            self.index.read_text(encoding="utf-8"),
            legacy_index.replace("guidelines/fixture.md", "guidelines/0001-fixture.md"),
        )
        checked = self.run_generator("--check")
        self.assertEqual(checked.returncode, 0, checked.stderr)

    def test_invalid_decision_names_and_dates_identify_the_file(self):
        self.write_document("decisions/0001-fixture.md", "2026-11-28")
        for name, date, message in [
            ("0002-fixture.md", "2026-11-28", "duplicate corpus slug"),
            ("plain.md", None, "cannot mix numbered and unnumbered"),
            ("002-other.md", "2026-11-28", "cannot mix numbered and unnumbered"),
            ("0001-other.md", "2026-11-28", "duplicate corpus number"),
            ("0000-other.md", "2026-11-28", "corpus numbers start at 0001"),
            ("0002-other.md", None, "valid first_seen"),
            ("0002-other.md", '"2026-02-29"', "valid first_seen"),
            ("0002-other.md", "2026-02-29", "invalid frontmatter"),
            ("0002-other.md", "2026-11-28T00:00:00Z", "valid first_seen"),
        ]:
            with self.subTest(name=name, date=date):
                path = self.write_document(f"decisions/{name}", date)
                result = self.run_generator()
                path.unlink()
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn(f"{path}: ", result.stderr)
                self.assertIn(message, result.stderr)
                self.assertFalse(self.index.exists())
        self.write_document("decisions/0009-other.md", "2025-11-28")
        self.write_document("guidelines/0001-guidance.md", "2026-11-29")
        valid = self.run_generator()
        self.assertEqual(valid.returncode, 0, valid.stderr)
        prefix = "<!-- agent-corpus-row "
        self.assertEqual([
            json.loads(line[len(prefix):-4])["path"]
            for line in self.index.read_text(encoding="utf-8").splitlines()
            if line.startswith(prefix)
        ], ["decisions/0001-fixture.md", "decisions/0009-other.md", "guidelines/0001-guidance.md"])

    def test_digit_prefixed_legacy_and_saved_append(self):
        old = self.write_document("decisions/2026-release.md")
        self.assertEqual(self.run_generator().returncode, 0)
        self.assertIn("decisions/2026-release.md", self.index.read_text())
        old.unlink()
        target = self.write_document("decisions/0001-2026-release.md", "2026-11-28")
        other = self.write_document("decisions/0002-release.md", "2026-11-28")
        record = {"schema_version": 1, "id": "digit-legacy", "path": "docs/agents/corpus/decisions/2026-release.md", "section": "Entries", "entry": {"chosen": "correct"}}
        records = self.repo / "history.json"
        records.write_text(json.dumps({"history": [{"event": "agent_corpus_append", "by": "system", "note": json.dumps(record)}]}))
        for _ in range(2):
            result = self.run_generator("--records", str(records))
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(target.read_text().count("<!-- corpus-append:"), 1)
        self.assertIn("correct", target.read_text())
        self.assertNotIn("correct", other.read_text())

    def test_old_path_materializes_once_in_numbered_topic(self):
        target = self.write_document("decisions/0001-orbit-requests.md", "2026-11-28")
        old_target = target.with_name("orbit-requests.md")
        record = {
            "schema_version": 1,
            "id": "decision:fixture",
            "path": old_target.relative_to(self.repo).as_posix(),
            "section": "Entries",
            "entry": {"chosen": "keep"},
        }
        records = self.repo / "history.json"
        records.write_text(json.dumps({"history": [{
            "event": "agent_corpus_append", "by": "system", "note": json.dumps(record),
        }]}), encoding="utf-8")
        first = self.run_generator("--records", str(records))
        self.assertEqual(first.returncode, 0, first.stderr)
        written = target.read_text(encoding="utf-8")
        self.assertEqual(written.count("<!-- corpus-append:"), 1)
        self.assertIn('"chosen": "keep"', written)
        self.assertFalse(old_target.exists())
        replay = self.run_generator("--records", str(records))
        self.assertEqual(replay.returncode, 0, replay.stderr)
        self.assertEqual(target.read_text(encoding="utf-8"), written)

    def test_materialize_accepts_eof_heading_and_rejects_nonstring_fields(self):
        target = self.write_document("decisions/fixture.md")
        original = target.read_text().rstrip("\n")
        target.write_text(original)
        record = dict(schema_version=1, id="eof-entry", path=target.relative_to(self.repo).as_posix(),
                      section="Entries", entry={"chosen": "at end"})
        records = self.repo / "history.json"
        for fields in ({"path": 12}, {"section": ["Entries"]}, {}):
            with self.subTest(fields=fields):
                records.write_text(json.dumps({"history": [{
                    "event": "agent_corpus_append", "by": "system",
                    "note": json.dumps(dict(record, **fields)),
                }]}))
                result = self.run_generator("--records", str(records))
                if fields:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn("invalid corpus append path or section", result.stderr)
                    self.assertEqual(target.read_text(), original)
                else:
                    self.assertEqual(result.returncode, 0, result.stderr)
                    self.assertIn('"chosen": "at end"', target.read_text())


if __name__ == "__main__":
    unittest.main()

#!/usr/bin/env python3
"""Positive and negative fixtures for the CodeQL extension schema gate."""

from __future__ import annotations

import importlib.util
from pathlib import Path
import sys
import subprocess
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
from guard_scratch import SCRATCH_ROOT


SCRIPTS = Path(__file__).resolve().parent
REPO_ROOT = SCRIPTS.parents[1]
CHECKER_PATH = SCRIPTS / "check-codeql-extension-schema.py"

_SPEC = importlib.util.spec_from_file_location("check_codeql_extension_schema", CHECKER_PATH)
if _SPEC is None or _SPEC.loader is None:
    raise RuntimeError(f"unable to load {CHECKER_PATH}")
CHECK = importlib.util.module_from_spec(_SPEC)
sys.modules["check_codeql_extension_schema"] = CHECK
_SPEC.loader.exec_module(CHECK)


PACK_YML = """name: constellation-works/orbit-rust-path-validation
version: 0.0.1
library: true

extensionTargets:
  codeql/rust-all: "*"

dataExtensions:
  - path-validation.yaml
"""

LEGACY_YML_PACK = PACK_YML.replace("path-validation.yaml", "path-validation.yml")

TWO_VALID_ROWS = """extensions:
  - addsTo:
      pack: codeql/rust-all
      extensible: barrierModel
    data:
      - [
          "orbit_store::driver::file::friction_store::validated_friction_root",
          "ReturnValue",
          "path-injection",
          "manual",
        ]
      - [
          "orbit_cmd::diagnostics::validated_diagnostics_file_path",
          "ReturnValue",
          "path-injection",
          "manual",
        ]
"""

FIVE_FIELD_MERGED_ROW = """extensions:
  - addsTo:
      pack: codeql/rust-all
      extensible: barrierModel
    data:
      - [
          "orbit_store::driver::file::friction_store::validated_friction_root",
          "orbit_cmd::diagnostics::validated_diagnostics_file_path",
          "ReturnValue.Field[core::result::Result::Ok(0)]",
          "path-injection",
          "manual",
        ]
"""

MALFORMED_YAML = """extensions:
  - addsTo:
      pack: codeql/rust-all
      extensible: barrierModel
    data:
      - [
          "crate::sanitize",
"""

MALFORMED_NESTED_SEQUENCE_PACK = """name: constellation-works/orbit-rust-path-validation
version: 0.0.1
library: true

extensionTargets:
  codeql/rust-all: "*"

dataExtensions:
  - foo: bar
    - baz
"""

UNSUPPORTED_PREDICATE = """extensions:
  - addsTo:
      pack: codeql/rust-all
      extensible: notAModel
    data:
      - [
          "crate::sanitize",
          "ReturnValue",
          "path-injection",
          "manual",
        ]
"""

UNSUPPORTED_PACK = """extensions:
  - addsTo:
      pack: codeql/java-all
      extensible: barrierModel
    data:
      - [
          "crate::sanitize",
          "ReturnValue",
          "path-injection",
          "manual",
        ]
"""

INVALID_ROW_TYPES = """extensions:
  - addsTo:
      pack: codeql/rust-all
      extensible: barrierModel
    data:
      - [
          "crate::sanitize",
          "ReturnValue",
          true,
          "manual",
        ]
"""

OVERBROAD_CALLABLE = """extensions:
  - addsTo:
      pack: codeql/rust-all
      extensible: barrierGuardModel
    data:
      - [
          "orbit_core::app::run::pipeline::*",
          "Argument[0]",
          "true",
          "path-injection",
          "manual",
        ]
"""

OVERBROAD_ACCESS_PATH = """extensions:
  - addsTo:
      pack: codeql/rust-all
      extensible: barrierGuardModel
    data:
      - [
          "orbit_core::app::run::pipeline::is_safe",
          "Argument[*]",
          "true",
          "path-injection",
          "manual",
        ]
"""

RELEASE_CALLABLE = "orbit_cmd::update::source::validated_release_url"
RELEASE_OUTPUT = "ReturnValue"
GIT_ARGV_CALLABLE = "orbit_common::fs::git::command::admitted_git_args"


def model_yaml(predicate, row):
    fields = "\n".join(f'          "{field}",' for field in row)
    return f"""extensions:
  - addsTo:
      pack: codeql/rust-all
      extensible: {predicate}
    data:
      - [
{fields}
        ]
"""


def release_row(callable_path=RELEASE_CALLABLE, output=RELEASE_OUTPUT, kind="transmission"):
    return [callable_path, output, kind, "manual"]


class CodeqlExtensionSchemaTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(prefix="orbit-codeql-schema-", dir=SCRATCH_ROOT)
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)

    def write_pack(self, data_yaml, pack_yml=None, data_filename="path-validation.yaml",
                   pack_filename="codeql-pack.yml"):
        pack_dir = self.root / ".github/codeql/extensions/orbit-rust-path-validation"
        pack_dir.mkdir(parents=True)
        (pack_dir / pack_filename).write_text(pack_yml or PACK_YML, encoding="utf-8")
        data_file = pack_dir / data_filename
        data_file.write_text(data_yaml, encoding="utf-8")
        return data_file

    def errors(self):
        return CHECK.validate_root(self.root)

    def test_two_valid_four_field_rows_pass(self):
        self.write_pack(TWO_VALID_ROWS)
        self.assertEqual(self.errors(), [])

    def test_flow_separators_through_cli(self):
        data_file = self.write_pack(TWO_VALID_ROWS)
        valid = '''extensions: [{addsTo: {pack: "codeql/rust-all", extensible: "barrierModel",}, data: [["orbit_store::driver::file::friction_store::validated_friction_root", "ReturnValue", "path-injection", "manual",],],},]
'''
        cases = {
            "valid nesting and trailing commas": (valid, None),
            "flow mapping list item with commented row": ('''extensions:
  - {addsTo: {pack: "codeql/rust-all", extensible: "barrierModel"},
     data: [
       # Closing bracket in the comment: ]
       ["orbit_store::driver::file::friction_store::validated_friction_root", # model target
        "ReturnValue", "path-injection", "manual"],
     ]}
''', None),
            "missing sequence comma": (valid.replace('"path-injection", "manual"',
                                                       '"path-injection" "manual"'), "flow sequence"),
            "repeated sequence comma": (valid.replace('"path-injection", "manual"',
                                                        '"path-injection",, "manual"'), "flow sequence"),
            "leading sequence comma": (valid.replace('data: [[', 'data: [,['), "flow sequence"),
            "missing mapping comma": (valid.replace('"codeql/rust-all", extensible:',
                                                      '"codeql/rust-all" extensible:'), "flow mapping"),
            "repeated mapping comma": (valid.replace('"codeql/rust-all", extensible:',
                                                       '"codeql/rust-all",, extensible:'), "flow mapping"),
            "leading mapping comma": (valid.replace('addsTo: {pack:', 'addsTo: {,pack:'), "flow mapping"),
        }
        for label, (source, diagnostic) in cases.items():
            with self.subTest(case=label):
                data_file.write_text(source, encoding="utf-8")
                result = subprocess.run(
                    [sys.executable, str(CHECKER_PATH), "--root", str(self.root)],
                    capture_output=True, text=True, timeout=120)
                if diagnostic is None:
                    self.assertEqual(result.returncode, 0, result.stderr)
                else:
                    self.assertNotEqual(result.returncode, 0, result.stdout)
                    self.assertIn("malformed YAML", result.stderr)
                    self.assertIn(diagnostic, result.stderr)
                    self.assertIn(data_file.relative_to(self.root).as_posix(), result.stderr)

    def test_five_field_merged_barrier_reports_file_predicate_and_row(self):
        data_file = self.write_pack(FIVE_FIELD_MERGED_ROW)
        errors = self.errors()
        self.assertEqual(len(errors), 1, errors)
        message = errors[0]
        self.assertIn(data_file.relative_to(self.root).as_posix(), message)
        self.assertIn("barrierModel", message)
        self.assertIn("row 1", message)
        self.assertIn("expected 4 fields", message)
        self.assertIn("found 5", message)

    def test_qlpack_manifest_is_discovered_and_validated(self):
        invalid_row = TWO_VALID_ROWS.replace("barrierModel", "noSuchModel", 1)
        data_file = self.write_pack(invalid_row, pack_filename="qlpack.yml")
        self.assertEqual([path.name for path in CHECK.discover_packs(self.root)], ["qlpack.yml"])
        errors = self.errors()
        self.assertTrue(errors, "a pack declared by qlpack.yml must be validated, not skipped")
        self.assertTrue(any(data_file.relative_to(self.root).as_posix() in error for error in errors), errors)
        valid = self.root / ".github/codeql/extensions/orbit-rust-path-validation/path-validation.yaml"
        valid.write_text(TWO_VALID_ROWS, encoding="utf-8")
        self.assertEqual(self.errors(), [])

    def test_malformed_yaml_fails_clearly(self):
        data_file = self.write_pack(MALFORMED_YAML)
        errors = self.errors()
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("malformed YAML", errors[0])
        self.assertIn(data_file.relative_to(self.root).as_posix(), errors[0])

    def test_malformed_nested_sequence_fails_clearly(self):
        # A sequence item nested under a "- key: value" mapping used to stall
        # the parser without advancing; the guard must refuse it promptly
        # with a path/location diagnostic (ORB-19558).
        pack_dir = self.root / ".github/codeql/extensions/orbit-rust-path-validation"
        pack_dir.mkdir(parents=True)
        pack_file = pack_dir / "codeql-pack.yml"
        pack_file.write_text(MALFORMED_NESTED_SEQUENCE_PACK, encoding="utf-8")
        (pack_dir / "path-validation.yaml").write_text(TWO_VALID_ROWS, encoding="utf-8")
        result = self._public_guard()
        self.assertEqual(result.returncode, 1, result.stdout)
        self.assertIn("malformed YAML", result.stderr)
        self.assertIn(pack_file.relative_to(self.root).as_posix(), result.stderr)
        self.assertIn("line 10", result.stderr)

    def test_duplicate_mapping_keys_fail_with_file_and_line(self):
        # One invalid model, spelled as an ordinary block map, a flow map and
        # a block sequence map (inline first key and a later repeat). Every
        # spelling must be refused at the repeated key's line, not overwritten.
        flow = TWO_VALID_ROWS.replace(
            "  - addsTo:\n      pack: codeql/rust-all\n      extensible: barrierModel\n",
            "  - addsTo: {pack: codeql/rust-all, extensible: barrierModel,\n"
            "             pack: codeql/java-all}\n")
        cases = {
            "block map": (TWO_VALID_ROWS.replace(
                "      extensible: barrierModel\n",
                "      extensible: barrierModel\n      pack: codeql/java-all\n"), 5, "pack"),
            "top-level block map": (TWO_VALID_ROWS + "extensions: []\n",
                                    len(TWO_VALID_ROWS.splitlines()) + 1, "extensions"),
            "flow map": (TWO_VALID_ROWS.replace(
                "  - addsTo:\n      pack: codeql/rust-all\n      extensible: barrierModel\n",
                "  - addsTo: {pack: codeql/rust-all, extensible: barrierModel, pack: codeql/java-all}\n"),
                2, "pack"),
            "multi-line flow map": (flow, 3, "pack"),
            "sequence map inline first key": (TWO_VALID_ROWS.replace(
                "    data:\n", "    addsTo:\n      pack: codeql/java-all\n    data:\n", 1), 5, "addsTo"),
            "sequence map later keys": (TWO_VALID_ROWS + "    data: []\n",
                                        len(TWO_VALID_ROWS.splitlines()) + 1, "data"),
            "sequence map scalar first key": (
                "extensions:\n  - pack: codeql/rust-all\n    extensible: barrierModel\n"
                "    pack: codeql/java-all\n", 4, "pack"),
        }
        data_file = self.write_pack(TWO_VALID_ROWS)
        relative = data_file.relative_to(self.root).as_posix()
        self.assertEqual(self._public_guard().returncode, 0)
        for label, (source, line, key) in cases.items():
            with self.subTest(case=label):
                self.assertNotEqual(source, TWO_VALID_ROWS)
                data_file.write_text(source, encoding="utf-8")
                result = self._public_guard()
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn(
                    f"{relative}: malformed YAML: line {line}: duplicate mapping key {key!r}",
                    result.stderr)

    def test_unsupported_predicate_fails_clearly(self):
        self.write_pack(UNSUPPORTED_PREDICATE)
        errors = self.errors()
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("unsupported extensible predicate 'notAModel'", errors[0])
        self.assertIn("codeql/rust-all", errors[0])

    def test_unsupported_pack_fails_clearly(self):
        self.write_pack(UNSUPPORTED_PACK)
        errors = self.errors()
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("unsupported extension pack 'codeql/java-all'", errors[0])

    def test_invalid_row_value_types_fail_clearly(self):
        self.write_pack(INVALID_ROW_TYPES)
        errors = self.errors()
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("barrierModel row 1", errors[0])
        self.assertIn("kind", errors[0])
        self.assertIn("expected a non-empty string", errors[0])
        self.assertIn("boolean", errors[0])

    def test_overbroad_callable_path_fails_clearly(self):
        self.write_pack(OVERBROAD_CALLABLE)
        errors = self.errors()
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("expected an exact Orbit callable path", errors[0])

    def test_overbroad_access_path_fails_clearly(self):
        self.write_pack(OVERBROAD_ACCESS_PATH)
        errors = self.errors()
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("expected an exact access path", errors[0])

    def test_ineffective_result_field_barriers_are_refused(self):
        data_file = self.write_pack(TWO_VALID_ROWS)
        for suffix in ("", ".Field[core::option::Option::Some(0)]"):
            with self.subTest(suffix=suffix):
                data_file.write_text(model_yaml("barrierModel", [
                    "orbit_common::storage::sqlite::validated_sqlite_path",
                    "ReturnValue.Field[core::result::Result::Ok(0)]" + suffix,
                    "path-injection", "manual",
                ]), encoding="utf-8")
                errors = self.errors()
                self.assertEqual(len(errors), 1, errors)
                self.assertIn("Result-field barriers do not block source-defined flow", errors[0],
                              "protects against silently ineffective path-validation models")

    def test_generated_style_yaml_discovery_includes_extension(self):
        data_file = self.write_pack(TWO_VALID_ROWS)
        discovered = CHECK.discover_packs(self.root)
        self.assertEqual(discovered, [data_file.parent / CHECK.PACK_FILENAMES[0]])
        self.assertEqual(self.errors(), [])

    def test_yml_extension_fails_generated_discovery_gate(self):
        self.write_pack(TWO_VALID_ROWS, LEGACY_YML_PACK, "path-validation.yml")
        errors = self.errors()
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("must end in '.yaml'", errors[0])
        self.assertIn(CHECK.GENERATED_EXTENSION_GLOB, errors[0])

    def test_release_transport_transmission_barrier_passes(self):
        self.write_pack(model_yaml("barrierModel", release_row()))
        self.assertEqual(self.errors(), [])

    def test_transmission_kind_rejected_for_unapproved_callable(self):
        self.write_pack(
            model_yaml("barrierModel", release_row("orbit_cmd::update::source::other_helper"))
        )
        errors = self.errors()
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("'transmission' model kind is only allowed", errors[0])

    def test_transmission_kind_rejected_for_broad_callable(self):
        self.write_pack(model_yaml("barrierModel", release_row("orbit_cmd::update::source::*")))
        errors = self.errors()
        self.assertTrue(
            any("expected an exact Orbit callable path" in error for error in errors), errors
        )
        self.assertTrue(any("only allowed for the reviewed" in error for error in errors), errors)

    def test_transmission_kind_rejected_for_unapproved_access_path(self):
        self.write_pack(model_yaml("barrierModel", release_row(output="ReturnValue.Field[core::result::Result::Ok(0)]")))
        errors = self.errors()
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("'transmission' model kind is only allowed", errors[0])

    def test_transmission_kind_rejected_for_unapproved_predicate(self):
        self.write_pack(
            model_yaml(
                "barrierGuardModel",
                [RELEASE_CALLABLE, "Argument[0]", "true", "transmission", "manual"],
            )
        )
        errors = self.errors()
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("barrierGuardModel row 1", errors[0])
        self.assertIn("'transmission' model kind is only allowed", errors[0])

    def test_transmission_kind_requires_manual_provenance(self):
        self.write_pack(
            model_yaml("barrierModel", [RELEASE_CALLABLE, RELEASE_OUTPUT, "transmission", "generated"])
        )
        errors = self.errors()
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("only 'manual' provenance is allowed", errors[0])

    def test_arbitrary_model_kind_rejected_for_release_callable(self):
        self.write_pack(model_yaml("barrierModel", release_row(kind="request-url")))
        errors = self.errors()
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("model kinds are allowed", errors[0])

    def test_path_injection_kind_still_accepted_for_orbit_callable(self):
        self.write_pack(
            model_yaml("barrierModel", release_row("orbit_cmd::update::source::other", kind="path-injection"))
        )
        self.assertEqual(self.errors(), [])

    def test_git_argv_command_injection_barrier_passes(self):
        self.write_pack(
            model_yaml(
                "barrierModel",
                release_row(GIT_ARGV_CALLABLE, kind="command-injection"),
            )
        )
        self.assertEqual(self.errors(), [])

    def test_command_injection_kind_rejected_for_unapproved_callable(self):
        self.write_pack(
            model_yaml(
                "barrierModel",
                release_row("orbit_common::fs::git::run_git", kind="command-injection"),
            )
        )
        errors = self.errors()
        self.assertEqual(len(errors), 1, errors)
        self.assertIn("'command-injection' model kind is only allowed", errors[0])

    def test_current_extension_files_pass(self):
        self.assertEqual(CHECK.validate_root(REPO_ROOT), [])

    def _public_guard(self):
        return subprocess.run(
            [sys.executable, str(CHECKER_PATH), "--root", str(self.root)],
            capture_output=True, text=True, timeout=120)

    def _assert_escape_refused(self, result, path, line):
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn("malformed YAML", result.stderr)
        self.assertIn("unsupported escape", result.stderr)
        self.assertIn(path.relative_to(self.root).as_posix(), result.stderr)
        self.assertIn(f"line {line}", result.stderr)

    def test_release_transport_unknown_escape_fails_closed(self):
        """The copied release-transport model with `\\:` must not certify.

        PyYAML's safe loader rejects that escape. The public guard used to
        decode it as a colon and exit 0.
        """
        extension = REPO_ROOT / ".github/codeql/extensions/orbit-rust-release-transport"
        source = (extension / "release-transport.yaml").read_text(encoding="utf-8")
        mutated = source.replace("::", "\\:\\:")
        self.assertNotEqual(source, mutated)
        pack_dir = self.root / ".github/codeql/extensions/orbit-rust-release-transport"
        pack_dir.mkdir(parents=True)
        (pack_dir / "codeql-pack.yml").write_text(
            (extension / "codeql-pack.yml").read_text(encoding="utf-8"), encoding="utf-8")
        data = pack_dir / "release-transport.yaml"
        data.write_text(mutated, encoding="utf-8")
        line = next(number for number, text in enumerate(mutated.splitlines(), start=1) if "\\:" in text)
        self._assert_escape_refused(self._public_guard(), data, line)

    def test_double_quoted_scalar_unknown_escape_fails_with_line(self):
        source = TWO_VALID_ROWS.replace("pack: codeql/rust-all", 'pack: "codeql/ru\\:st-all"', 1)
        data = self.write_pack(source)
        line = next(number for number, text in enumerate(source.splitlines(), start=1) if "\\:" in text)
        self._assert_escape_refused(self._public_guard(), data, line)

    def test_pack_declaration_unknown_escape_fails_with_line(self):
        pack = PACK_YML.replace("  - path-validation.yaml", '  - "path-validation.\\:yaml"')
        data = self.write_pack(TWO_VALID_ROWS, pack)
        pack_file = data.parent / "codeql-pack.yml"
        line = next(number for number, text in enumerate(pack.splitlines(), start=1) if "\\:" in text)
        self._assert_escape_refused(self._public_guard(), pack_file, line)

    def test_quoted_key_unknown_escape_fails_with_line(self):
        pack = '"na\\:me": example\n' + PACK_YML
        data = self.write_pack(TWO_VALID_ROWS, pack)
        pack_file = data.parent / "codeql-pack.yml"
        self._assert_escape_refused(self._public_guard(), pack_file, 1)

    def test_supported_double_quoted_escapes_round_trip(self):
        # YAML source uses the five supported double-quoted escapes. The pack
        # name is not a schema field, so a successful public run shows the
        # decoder accepted them; load_yaml checks the characters.
        encoded = "\"ok\\n\\t\\r\\\"\\\\\""
        pack = PACK_YML.replace(
            "name: constellation-works/orbit-rust-path-validation",
            f"name: {encoded}",
            1,
        )
        loaded = CHECK.load_yaml(pack)
        self.assertEqual(loaded["name"], "ok\n\t\r\"\\")
        for source, expected in (
            ("key: \"a\\tb\"\n", "a\tb"),
            ("key: \"a\\nb\"\n", "a\nb"),
            ("key: \"a\\rb\"\n", "a\rb"),
            ("key: \"a\\\"b\"\n", "a\"b"),
            ("key: \"a\\\\b\"\n", "a\\b"),
            ("key: 'it''s'\n", "it's"),
        ):
            self.assertEqual(CHECK.load_yaml(source)["key"], expected, source)
        self.write_pack(TWO_VALID_ROWS, pack)
        result = self._public_guard()
        self.assertEqual(result.returncode, 0, result.stderr)


if __name__ == "__main__":
    unittest.main()

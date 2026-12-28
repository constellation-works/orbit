#!/usr/bin/env python3
"""Survey a release range for breaking changes and decide the version bump.

Read-only and offline except for `orbit task show`, which supplies each landed
task's tags and execution summary. Without Orbit (`--offline`, or the CLI is
missing or fails) tasks come from commit subjects and `Orbit-Task` trailers; task-store tags
and execution summaries are unavailable, so the decision rests on the detector.

Mechanical signals, each compared against the commit's first parent:

- schema-version   SUPPORTED_SCHEMA_VERSION increased
- layout-version   SUPPORTED_LAYOUT_VERSION increased
- cli-help         a command, flag or possible value gone from the help goldens
- mcp-schema       a non-additive change in the MCP tools/list snapshot
- persisted-field  a field added to a `#[serde(deny_unknown_fields)]` type in a
                   persisted-type crate (older binaries reject the new record)
- deprecated-key   an entry added to DEPRECATED_CONFIG_KEYS
- seeded-asset     a seeded routine, activity or job asset removed

The bump is minor when any landed task carries the `breaking-change` tag or the
detector found a signal, otherwise patch. `### Breaking` bullets come from
each breaking task's `Breaking:` execution-summary line, one line per change
in the form `X -> do Y` (STD-09 §R19).

Usage:
  scripts/release/release-breaking-changes.py [--range A..B] [--json] [--offline]
"""

import argparse
import json
import re
import subprocess
import sys
from pathlib import PurePosixPath

from release_mcp_schema import McpSnapshotError, compare_mcp_catalogs, mcp_tools

BREAKING_TAG = "breaking-change"

SCHEMA_VERSION = "crates/orbit-store/src/driver/sqlite/host/ledger/status.rs"
SCHEMA_REGISTRY = "crates/orbit-store/src/driver/sqlite/host/schema/mod.rs"
LEGACY_SCHEMA_REGISTRY = "crates/orbit-store/src/driver/sqlite/migration/ledger/registry.rs"
LAYOUT_REGISTRY = "crates/orbit-store/src/migrate/layout/registry.rs"
LEGACY_LAYOUT_REGISTRY = "crates/orbit-store/src/workflow/layout/registry.rs"
HELP_GOLDENS = "crates/orbit-cli/tests/help_goldens"
MCP_SNAPSHOT = "crates/orbit-cli/tests/snapshots/mcp_tools_list.json"
CONFIG_KEYS = "crates/orbit-config/src/registry/key.rs"
LEGACY_CONFIG_KEYS = "crates/orbit-config/src/registry/keys.rs"
SEEDED_ASSET_DIRS = tuple(f"crates/orbit-core/assets/{kind}/"
                          for kind in ("routines", "activities", "jobs"))
# Crates whose deny_unknown_fields types are records Orbit stores or exchanges
# between hosts (task envelope, relations, regression data, run state). Config,
# CLI and tool-input types elsewhere are read only from input the user writes.
PERSISTED_TYPE_ROOTS = ("crates/orbit-types/src/", "crates/orbit-store/src/")

# One id of a bracketed list: `[ORB-1]`, `[ORB-1] [ORB-2]`, or the older
# comma-separated `[ORB-1, ORB-2]`.
BRACKETED_IDS = re.compile(r"\[([A-Z][A-Z0-9]*-\d+(?:,\s*[A-Z][A-Z0-9]*-\d+)*)\]")
TASK_ID_VALUE = re.compile(r"^[A-Z][A-Z0-9]*-\d+$")
TASK_BODY_LINE = re.compile(r"^Orbit-Task:[ \t]*([A-Z][A-Z0-9]*-\d+)[ \t]*$", re.MULTILINE)
VERSION_TAG = re.compile(r"^v(\d+)\.(\d+)\.(\d+)$")
BREAKING_LINE = re.compile(r"^\s*(?:[-*]\s+)?(?:\*\*)?Breaking:(?:\*\*)?\s*(.+?)\s*$")


class Git:
    """Reads commits and blobs from one repository."""

    def __init__(self, repo):
        self.repo = repo
        self._blobs = {}
        self._trees = {}

    def run(self, *args, check=True):
        result = subprocess.run(["git", "-C", self.repo, *args],
                                capture_output=True, text=True)
        if check and result.returncode != 0:
            raise SystemExit(f"release-breaking-changes: git {' '.join(args)} failed: "
                             f"{result.stderr.strip()}")
        return result

    def show(self, rev, path):
        """The text of `path` at `rev`, or None when it does not exist there."""
        key = (rev, path)
        if key not in self._blobs:
            result = self.run("show", f"{rev}:{path}", check=False)
            self._blobs[key] = result.stdout if result.returncode == 0 else None
        return self._blobs[key]

    def snapshot(self, rev, path):
        """The text of `path` at `rev`, or None when `rev`'s tree does not hold it.

        Unlike `show`, a path the tree lists but whose blob cannot be read stops
        the survey, naming the revision and path, instead of reading as absent.
        """
        listing = self.run("ls-tree", "--full-tree", rev, "--", path, check=False)
        if listing.returncode == 0 and not listing.stdout.strip():
            return None
        result = None
        if listing.returncode == 0:
            result = self.run("show", f"{rev}:{path}", check=False)
            if result.returncode == 0:
                return result.stdout
        failure = result or listing
        raise SystemExit(f"release-breaking-changes: cannot read {path} at "
                         f"{self.resolve(rev)}: {failure.stderr.strip()}")

    def resolve(self, rev):
        """The commit id `rev` names, or `rev` itself when it names none."""
        found = self.run("rev-parse", "--verify", "--quiet", f"{rev}^{{commit}}", check=False)
        return found.stdout.strip() or rev

    def tree_files(self, rev, directory):
        """{path: text} for every file under `directory` at `rev`, cached by tree id."""
        tree = self.run("rev-parse", "--verify", "--quiet", f"{rev}:{directory}", check=False)
        tree_id = tree.stdout.strip()
        if tree.returncode != 0 or not tree_id:
            return {}
        if tree_id not in self._trees:
            # --full-tree: the pathspec and the output stay root-relative even
            # when --repo names a subdirectory of the repository.
            listing = self.run("ls-tree", "-r", "--name-only", "--full-tree",
                               rev, "--", directory).stdout
            self._trees[tree_id] = {path: self.show(rev, path)
                                    for path in listing.splitlines() if path}
        return self._trees[tree_id]


# ---------------------------------------------------------------- detectors


def signal(kind, path, detail):
    return {"signal": kind, "file": path, "detail": detail}


def const_value(text, name):
    if text is None:
        return None
    match = re.search(rf"\b{name}\s*:\s*\w+\s*=\s*(\d+)\s*;", text)
    return int(match.group(1)) if match else None


def detect_version_bumps(git, parent, commit, changed):
    found = []
    for paths, name, kind in (
        ((SCHEMA_VERSION, SCHEMA_REGISTRY, LEGACY_SCHEMA_REGISTRY), "SUPPORTED_SCHEMA_VERSION", "schema-version"),
        ((LAYOUT_REGISTRY, LEGACY_LAYOUT_REGISTRY), "SUPPORTED_LAYOUT_VERSION", "layout-version"),
    ):
        if changed.isdisjoint(paths):
            continue
        new_path, new = next(
            ((path, val) for path in paths if (val := const_value(git.show(commit, path), name)) is not None),
            (None, None),
        )
        old = next(
            (val for path in paths if (val := const_value(git.show(parent, path), name)) is not None),
            None,
        )
        if old is not None and new is not None and new > old:
            found.append(signal(kind, new_path, f"{name} {old} → {new}"))
    return found


HELP_SECTION = re.compile(r"^([A-Z][^\n]*):\s*$")
HELP_COMMAND_ENTRY = re.compile(r"^  ([a-z][a-z0-9-]*)(?:\s{2,}\S.*)?$")
HELP_FLAG = re.compile(r"^\s+(?:(-[A-Za-z0-9]),\s+)?(--[a-z0-9][a-z0-9-]*)|^\s+(-[A-Za-z0-9])(?=[\s<]|$)")
HELP_INLINE_VALUES = re.compile(r"\[(?:possible )?values: ([^\]]*)\]")
HELP_NAMED_VALUES = re.compile(r'\[see "([^"]+ values)"\]')
HELP_VALUES_HEADING = re.compile(r"^([-<\[][^\n]* values):$")
HELP_VALUE_ROW = re.compile(r"^  ([^\s,]+)(?:\s{2,}\S.*)?$")
HELP_VALUE_LIST = re.compile(r"^  \S+(?:, \S+)*,?$")
HELP_SPELLED_VALUES = re.compile(r"<([^<>\s|]+(?:\|[^<>\s|]+)+)>")
HELP_LISTED_VALUE = re.compile(r"^\s+- ([^\s:]+)(?::|\s*$)")
HELP_ARGUMENT = re.compile(r"^\s+[<\[]([A-Za-z0-9_.-]+)[>\]]")


def help_surface(text):
    """(command path, {commands}, {flags}, {(option, value)}) for one help golden.

    Reads both layouts a release range can span: clap's own, with values below
    the option, and the one-line rows, whose long value lists stand under a
    `--flag values:` heading that each owning row names.
    """
    commands, flags, values = set(), set(), set()
    named, listed_under = [], {}
    usage = None
    section = None
    option = None
    for line in text.splitlines():
        if usage is None:
            if line.startswith("Usage: "):
                words = []
                for word in line[len("Usage: "):].split():
                    if word[0] in "[<":
                        break
                    words.append(word)
                usage = " ".join(words)
            continue
        values_heading = HELP_VALUES_HEADING.match(line)
        if values_heading:
            section = "values"
            option = None
            under = listed_under.setdefault(values_heading.group(1), set())
            continue
        header = HELP_SECTION.match(line)
        if header:
            section = header.group(1).lower()
            option = None
            continue
        if section is None:
            continue
        if section == "values":
            row = HELP_VALUE_ROW.match(line)
            if row:
                under.add(row.group(1))
            elif HELP_VALUE_LIST.match(line):
                under.update(value.strip() for value in line.split(",") if value.strip())
        elif "option" in section or section == "arguments":
            flag = HELP_FLAG.match(line)
            argument = HELP_ARGUMENT.match(line) if section == "arguments" else None
            if flag:
                names = [name for name in flag.groups() if name]
                flags.update(names)
                option = names[-1]
            elif argument:
                option = f"<{argument.group(1)}>"
            if option:
                for listed in HELP_INLINE_VALUES.findall(line):
                    values.update((option, value.strip()) for value in listed.split(",")
                                  if value.strip())
                if flag or argument:
                    named.extend((option, title) for title in HELP_NAMED_VALUES.findall(line))
                    spelled = HELP_SPELLED_VALUES.search(line.strip().split("  ", 1)[0])
                    if spelled:
                        values.update((option, value) for value in spelled.group(1).split("|"))
                listed = HELP_LISTED_VALUE.match(line)
                if listed and not flag:
                    values.add((option, listed.group(1)))
        elif section not in ("examples", "usage"):
            entry = HELP_COMMAND_ENTRY.match(line)
            if entry:
                commands.add(entry.group(1))
    for option, title in named:
        values.update((option, value) for value in listed_under.get(title, ()))
    return usage, commands, flags, values


def help_inventory(files):
    """Every command, flag and possible value the help goldens show."""
    commands, flags, values = set(), set(), set()
    for path, text in files.items():
        if not path.endswith(".txt") or text is None:
            continue
        usage, subcommands, own_flags, own_values = help_surface(text)
        if not usage:
            continue
        commands.add(usage)
        commands.update(f"{usage} {name}" for name in subcommands)
        flags.update((usage, flag) for flag in own_flags)
        values.update((usage, option, value) for option, value in own_values)
    return commands, flags, values


def detect_help_removals(git, parent, commit, changed):
    if not any(path.startswith(HELP_GOLDENS + "/") for path in changed):
        return []
    old = help_inventory(git.tree_files(parent, HELP_GOLDENS))
    new = help_inventory(git.tree_files(commit, HELP_GOLDENS))
    removed_commands = old[0] - new[0]
    found = []
    for command in sorted(removed_commands):
        parent_command = command.rsplit(" ", 1)[0]
        if " " not in command or parent_command not in removed_commands:
            found.append(signal("cli-help", HELP_GOLDENS, f"command `{command}` removed"))
    # A subcommand golden repeats the program's global options; one that still
    # exists at the program root was moved, not removed.
    root_flags = {flag for usage, flag in new[1] if " " not in usage}
    root_values = {(option, value) for usage, option, value in new[2] if " " not in usage}
    removed_flags = {(usage, flag) for usage, flag in old[1] - new[1]
                     if usage not in removed_commands and flag not in root_flags}
    for usage, flag in sorted(removed_flags):
        found.append(signal("cli-help", HELP_GOLDENS, f"flag `{usage} {flag}` removed"))
    for usage, option, value in sorted(old[2] - new[2]):
        if (usage in removed_commands or (usage, option) in removed_flags
                or (option, value) in root_values):
            continue
        found.append(signal("cli-help", HELP_GOLDENS,
                            f"possible value `{value}` of `{usage} {option}` removed"))
    return found


def detect_mcp_changes(git, parent, commit, changed):
    if MCP_SNAPSHOT not in changed:
        return []
    catalogs = []
    for rev in (parent, commit):
        try:
            catalogs.append(mcp_tools(git.snapshot(rev, MCP_SNAPSHOT)))
        except McpSnapshotError as error:
            raise SystemExit(f"release-breaking-changes: cannot decode {MCP_SNAPSHOT} "
                             f"at {git.resolve(rev)}: {error}") from error
    return [signal("mcp-schema", MCP_SNAPSHOT, detail)
            for detail in compare_mcp_catalogs(*catalogs)]


RUST_ITEM = re.compile(
    r"^[ \t]*(?:pub(?:\([^)\n]*\))?[ \t]+)?(?P<kind>struct|enum)[ \t]+"
    r"(?P<name>[A-Za-z_][A-Za-z0-9_]*)[^{;]*\{", re.M)
RUST_FIELD = re.compile(r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:r#)?([a-z_][a-z0-9_]*)\s*:(?!:)")
RUST_VARIANT = re.compile(r"^\s*([A-Z][A-Za-z0-9_]*)\s*\{")


RAW_STRING_PREFIX = re.compile(r'(?:br|cr|r)(?P<hashes>#*)"')


def _mask_rust_source(text):
    """Return `(no_comments, masked)` with identical length and newlines to `text`.

    `no_comments` replaces `//` and nested `/* ... */` comments with spaces while
    respecting string/raw-string/char literals. `masked` additionally replaces
    string, raw-string, and char literal contents with spaces so brace, bracket,
    item, and attribute matching cannot be misled by comments or quoted text.
    """
    no_comments = list(text)
    masked = list(text)
    length = len(text)
    index = 0

    def blank(buf, start, end):
        for pos in range(start, end):
            if text[pos] != "\n":
                buf[pos] = " "

    def ident_before(pos):
        return pos > 0 and (text[pos - 1].isalnum() or text[pos - 1] == "_")

    while index < length:
        ch = text[index]
        # Line comment: // ...
        if ch == "/" and index + 1 < length and text[index + 1] == "/":
            end = text.find("\n", index + 2)
            end = length if end < 0 else end
            blank(no_comments, index, end)
            blank(masked, index, end)
            index = end
            continue
        # Nested block comment: /* ... */
        if ch == "/" and index + 1 < length and text[index + 1] == "*":
            start = index
            index += 2
            nest = 1
            while index < length and nest:
                if text[index] == "/" and index + 1 < length and text[index + 1] == "*":
                    nest += 1
                    index += 2
                elif text[index] == "*" and index + 1 < length and text[index + 1] == "/":
                    nest -= 1
                    index += 2
                else:
                    index += 1
            blank(no_comments, start, index)
            blank(masked, start, index)
            continue
        # Raw string literal: r#"..."#, br#"..."#, cr#"..."#
        if ch in ("r", "b", "c") and not ident_before(index):
            raw_match = RAW_STRING_PREFIX.match(text, index)
            if raw_match:
                closing = '"' + raw_match.group("hashes")
                end = text.find(closing, raw_match.end())
                end = length if end < 0 else end + len(closing)
                blank(masked, index, end)
                index = end
                continue
        # Normal / byte / C string literal: "...", b"...", c"..."
        if ch == '"' or (ch in ("b", "c") and not ident_before(index)
                         and index + 1 < length and text[index + 1] == '"'):
            start = index
            index = index + 2 if ch != '"' else index + 1
            escaped = False
            while index < length:
                c = text[index]
                index += 1
                if escaped:
                    escaped = False
                elif c == "\\":
                    escaped = True
                elif c == '"':
                    break
            blank(masked, start, index)
            continue
        # Char / byte-char literal: 'a', '\'', '\u{...}', b'{' (not lifetimes like 'a)
        if ch == "'" or (ch == "b" and not ident_before(index)
                         and index + 1 < length and text[index + 1] == "'"):
            quote = index + 1 if ch == "b" else index
            end = None
            if quote + 2 < length and text[quote + 1] == "\\":
                pos = quote + 2
                if pos < length and text[pos] != "\n":
                    pos += 1
                    while pos < length and text[pos] not in ("'", "\n") and pos - quote <= 12:
                        pos += 1
                    if pos < length and text[pos] == "'":
                        end = pos + 1
            elif (quote + 2 < length and text[quote + 1] not in ("'", "\n", "\\")
                  and text[quote + 2] == "'"):
                end = quote + 3
            if end is not None:
                blank(masked, index, end)
                index = end
                continue
        index += 1
    return "".join(no_comments), "".join(masked)


def strip_rust_comments(text):
    return _mask_rust_source(text)[0]


def item_attributes(masked_text, start):
    """The attribute lines directly above the item starting at `start` (on masked source)."""
    lines = masked_text[:start].splitlines()
    attrs = []
    for line in reversed(lines):
        code = line.strip()
        if code.endswith((";", "{", "}")):
            break
        attrs.append(code)
    return " ".join(reversed(attrs))


def deny_unknown_types(text):
    """{type name: {field}} for each deny_unknown_fields struct or enum in a Rust file."""
    if text is None:
        return {}

    def field_is_skipped(attributes):
        if not attributes:
            return False
        _, attribute_text = _mask_rust_source(attributes)
        # Match a serde attribute anywhere outside comments and string literals:
        # scanning `attribute_text` directly keeps regular and raw strings
        # masked so quoted commas, parens, or `skip` examples cannot confuse
        # argument splitting.
        serde_attribute = re.compile(r"#\s*\[\s*serde\s*\(")
        for match in serde_attribute.finditer(attribute_text):
            arguments, argument, depth = [], [], 1
            index = match.end()
            while index < len(attribute_text) and depth:
                char = attribute_text[index]
                if char == "(":
                    depth += 1
                    argument.append(char)
                elif char == ")":
                    depth -= 1
                    if depth == 0:
                        arguments.append("".join(argument))
                        break
                    argument.append(char)
                elif char == "," and depth == 1:
                    arguments.append("".join(argument))
                    argument = []
                else:
                    argument.append(char)
                index += 1
            if any(argument.split("=", 1)[0].strip() in {"skip", "skip_serializing"}
                   for argument in arguments):
                return True
        return False

    def split_leading_attributes(raw_line, masked_line, attr_buf, attr_depth, pending):
        """Consume leading `#[...]` attributes (including multiline continuations).

        Returns `(rest_raw, rest_masked, attr_buf, attr_depth)` with any
        completed attributes appended to `pending`.
        """
        pos = 0
        length = len(masked_line)
        if attr_buf is not None:
            while pos < length and attr_depth > 0:
                ch = masked_line[pos]
                if ch == "[":
                    attr_depth += 1
                elif ch == "]":
                    attr_depth -= 1
                pos += 1
            if attr_depth == 0:
                pending.append(attr_buf + "\n" + raw_line[:pos])
                attr_buf = None
            else:
                return "", "", attr_buf + "\n" + raw_line, attr_depth
        while pos < length:
            while pos < length and masked_line[pos].isspace():
                pos += 1
            if pos >= length or masked_line[pos] != "#":
                break
            probe = pos + 1
            while probe < length and masked_line[probe].isspace():
                probe += 1
            if probe < length and masked_line[probe] == "!":
                probe += 1
                while probe < length and masked_line[probe].isspace():
                    probe += 1
            if probe >= length or masked_line[probe] != "[":
                break
            attr_start = pos
            attr_depth = 1
            pos = probe + 1
            while pos < length and attr_depth > 0:
                ch = masked_line[pos]
                if ch == "[":
                    attr_depth += 1
                elif ch == "]":
                    attr_depth -= 1
                pos += 1
            if attr_depth == 0:
                pending.append(raw_line[attr_start:pos])
            else:
                return "", "", raw_line[attr_start:], attr_depth
        return raw_line[pos:], masked_line[pos:], None, 0

    def split_top_level_commas(raw_slice, masked_slice):
        parts = []
        start = 0
        nest = 0
        for idx, ch in enumerate(masked_slice):
            if ch in "([<":
                nest += 1
            elif ch in ")]>" and nest > 0:
                nest -= 1
            elif ch == "," and nest == 0:
                parts.append((raw_slice[start:idx], masked_slice[start:idx]))
                start = idx + 1
        parts.append((raw_slice[start:], masked_slice[start:]))
        return parts

    no_comments, masked = _mask_rust_source(text)
    types = {}
    for match in RUST_ITEM.finditer(masked):
        attrs = item_attributes(masked, match.start())
        if not re.search(r"\bdeny_unknown_fields\b", attrs):
            continue
        depth, start, index = 1, match.end(), match.end()
        while index < len(masked) and depth:
            depth += {"{": 1, "}": -1}.get(masked[index], 0)
            index += 1
        body_raw = no_comments[start:index - 1]
        body_masked = masked[start:index - 1]
        fields, depth, variant = set(), 1, None
        pending_attributes, attr_buf, attr_depth = [], None, 0
        for raw_line, masked_line in zip(body_raw.splitlines(), body_masked.splitlines()):
            line_brace_delta = masked_line.count("{") - masked_line.count("}")
            rest_raw, rest_masked, attr_buf, attr_depth = split_leading_attributes(
                raw_line, masked_line, attr_buf, attr_depth, pending_attributes)
            stripped = rest_masked.strip()
            if attr_buf is None and stripped:
                if match.group("kind") == "struct" and depth == 1:
                    field = RUST_FIELD.match(rest_masked)
                    if field:
                        if not field_is_skipped("\n".join(pending_attributes)):
                            fields.add(field.group(1))
                        pending_attributes = []
                    else:
                        pending_attributes = []
                elif match.group("kind") == "enum":
                    if depth == 1:
                        opened = RUST_VARIANT.match(rest_masked)
                        variant_skipped = field_is_skipped("\n".join(pending_attributes))
                        variant = opened.group(1) if opened and not variant_skipped else None
                        if opened and not variant_skipped and "}" in rest_masked:  # `Variant { a: A, b: B },`
                            close_idx = rest_masked.rindex("}")
                            inline_raw = rest_raw[opened.end():close_idx]
                            inline_masked = rest_masked[opened.end():close_idx]
                            for part_raw, part_masked in split_top_level_commas(inline_raw, inline_masked):
                                part_attrs = []
                                _, field_masked, part_buf, _ = split_leading_attributes(
                                    part_raw, part_masked, None, 0, part_attrs)
                                if part_buf is not None:
                                    continue
                                field = RUST_FIELD.match(field_masked)
                                if field and not field_is_skipped("\n".join(part_attrs)):
                                    fields.add(f"{variant}.{field.group(1)}")
                        pending_attributes = []
                    elif depth == 2 and variant:
                        field = RUST_FIELD.match(rest_masked)
                        if field:
                            if not field_is_skipped("\n".join(pending_attributes)):
                                fields.add(f"{variant}.{field.group(1)}")
                            pending_attributes = []
                        else:
                            pending_attributes = []
            depth += line_brace_delta
        types[match.group("name")] = fields
    return types


def persisted_type_file(path):
    parts = PurePosixPath(path).parts
    return (path.endswith(".rs") and path.startswith(PERSISTED_TYPE_ROOTS)
            and "tests" not in parts and not path.endswith(("/tests.rs", "_tests.rs")))


def detect_persisted_fields(git, parent, commit, changed, renamed_from):
    paths = [path for path in changed if persisted_type_file(path)]
    if not paths:
        return []
    found = []
    for path in sorted(paths):
        old = deny_unknown_types(git.show(parent, renamed_from.get(path, path)))
        new = deny_unknown_types(git.show(commit, path))
        for name in sorted(new.keys() & old.keys()):
            for field in sorted(new[name] - old[name]):
                found.append(signal("persisted-field", path,
                                    f"field `{field}` added to deny_unknown_fields type `{name}`"))
    return found


def deprecated_keys(text):
    if text is None:
        return set()
    match = re.search(r"DEPRECATED_CONFIG_KEYS\s*:[^=]*=\s*&\[(.*?)\n\];", text, re.S)
    if not match:
        return set()
    return set(re.findall(r"\(\s*\"([^\"]+)\"", strip_rust_comments(match.group(1))))


def detect_deprecated_keys(git, parent, commit, changed):
    if changed.isdisjoint((CONFIG_KEYS, LEGACY_CONFIG_KEYS)):
        return []
    # The release range can span the registry file move. Find the owner at
    # each revision so the move itself does not signal new deprecations.
    source = CONFIG_KEYS
    current = git.show(commit, source)
    if current is None:
        source = LEGACY_CONFIG_KEYS
        current = git.show(commit, source)
    previous = git.show(parent, CONFIG_KEYS)
    if previous is None:
        previous = git.show(parent, LEGACY_CONFIG_KEYS)
    added = deprecated_keys(current) - deprecated_keys(previous)
    return [signal("deprecated-key", source, f"`{key}` added to DEPRECATED_CONFIG_KEYS")
            for key in sorted(added)]


def detect_seeded_removals(deleted):
    return [signal("seeded-asset", path, "seeded asset removed")
            for path in sorted(deleted) if path.startswith(SEEDED_ASSET_DIRS)]


def detect_commit(git, commit):
    """Every signal one commit carries, against its first parent."""
    parent = f"{commit}^"
    if git.run("rev-parse", "--verify", "--quiet", parent, check=False).returncode != 0:
        return []
    status = git.run("diff", "--name-status", "-M", parent, commit).stdout
    changed, deleted, renamed_from = set(), set(), {}
    for line in status.splitlines():
        fields = line.split("\t")
        code = fields[0][:1]
        if code == "R":
            renamed_from[fields[2]] = fields[1]
            changed.update(fields[1:3])
            deleted.add(fields[1])
        elif code == "D":
            deleted.add(fields[1])
            changed.add(fields[1])
        else:
            changed.add(fields[-1])
    return (detect_version_bumps(git, parent, commit, changed)
            + detect_help_removals(git, parent, commit, changed)
            + detect_mcp_changes(git, parent, commit, changed)
            + detect_persisted_fields(git, parent, commit, changed, renamed_from)
            + detect_deprecated_keys(git, parent, commit, changed)
            + detect_seeded_removals(deleted))


# ---------------------------------------------------------------- tasks


def load_task(orbit, repo, task_id):
    """The task's title, tags and execution summary from Orbit, or None."""
    try:
        result = subprocess.run(
            [orbit, "task", "show", task_id, "--json",
             "--fields", "id,title,status,tags,execution_summary"],
            cwd=repo, capture_output=True, text=True, timeout=120)
    except (OSError, subprocess.TimeoutExpired):
        return None
    if result.returncode != 0:
        return None
    try:
        record = json.loads(result.stdout)
    except json.JSONDecodeError:
        return None
    return record if isinstance(record, dict) else None


def breaking_notes(summary):
    return [match.group(1) for line in (summary or "").splitlines()
            if (match := BREAKING_LINE.match(line))]


def changelog_bullets(task):
    reference = f"([{task['id']}])" if task["id"] else f"(commit {task['commits'][0]})"
    theme = task["title"] or task["id"] or task["commits"][0]
    if task["breaking_notes"]:
        # STD-09 §R19: one line per change with an ASCII `->` migration.
        # Task notes may still use `→`; normalize so the draft always complies.
        return [f"- **{theme}**: {note.replace('→', '->')} {reference}"
                for note in task["breaking_notes"]]
    who = task["id"] or f"commit {task['commits'][0]}"
    return [f"- **{theme}**: TODO: {who} has no `Breaking:` note; say what breaks and "
            f"the migration (`x removed -> use y`). {reference}"]


# ---------------------------------------------------------------- survey


def default_range(git):
    described = git.run("describe", "--tags", "--abbrev=0", "--match", "v[0-9]*.[0-9]*.[0-9]*",
                        "HEAD", check=False)
    if described.returncode != 0:
        raise SystemExit("release-breaking-changes: no vX.Y.Z tag reaches HEAD; pass --range")
    return f"{described.stdout.strip()}..HEAD"


def next_versions(base):
    match = VERSION_TAG.match(base)
    if not match:
        return None, {}
    major, minor, patch = (int(part) for part in match.groups())
    return (f"{major}.{minor}.{patch}",
            {"minor": f"{major}.{minor + 1}.0", "patch": f"{major}.{minor}.{patch + 1}"})


def commit_task_ids(subject, body):
    """Every task id a commit names, in first-seen order: the subject's
    bracketed ids (each `[ID]`, or an older `[ID, ID]` list), then its
    `Orbit-Task` lines anywhere in the body, including squash commit messages."""
    ids = []
    candidates = [part.strip() for group in BRACKETED_IDS.findall(subject)
                  for part in group.split(",")]
    candidates += TASK_BODY_LINE.findall(body)
    for candidate in candidates:
        if TASK_ID_VALUE.match(candidate) and candidate not in ids:
            ids.append(candidate)
    return ids


def survey(repo, revision_range, orbit, offline):
    git = Git(repo)
    revision_range = revision_range or default_range(git)
    if "..." in revision_range:
        raise SystemExit(
            "release-breaking-changes: --range A...B is not accepted; use A..B")
    if ".." not in revision_range:
        raise SystemExit("release-breaking-changes: --range must be A..B")
    base, head = revision_range.split("..", 1)
    head = head or "HEAD"
    log = git.run("log", "--no-merges", "--reverse",
                  "--pretty=%H%x1f%s%x1f%b%x1e",
                  f"{base}..{head}").stdout
    commits, tasks, signals = [], {}, []
    for record in log.split("\x1e"):
        record = record.strip("\n")
        if not record:
            continue
        sha, _, rest = record.partition("\x1f")
        subject, _, body = rest.partition("\x1f")
        ids = commit_task_ids(subject, body)
        task_id = ids[-1] if ids else None
        commits.append({"commit": sha[:10], "subject": subject, "task": task_id,
                        "tasks": ids})
        found_signals = detect_commit(git, sha)
        for found in found_signals:
            found.update(commit=sha[:10], task=task_id, subject=subject)
            signals.append(found)
        for key in ids or [sha[:10]]:
            task = tasks.setdefault(key, {"id": key if ids else None, "title": None,
                                          "commits": [], "tags": [], "tagged": False,
                                          "signals": [], "breaking_notes": [],
                                          "subject": subject})
            task["commits"].append(sha[:10])
            task["signals"].extend(found_signals)

    source, unread = "commit-subjects", []
    if not offline:
        loaded = 0
        for task in tasks.values():
            if not task["id"]:
                continue
            record = load_task(orbit, repo, task["id"])
            if record is None:
                unread.append(task["id"])
                continue
            loaded += 1
            task["title"] = record.get("title") or None
            task["tags"] = list(record.get("tags") or [])
            task["tagged"] = BREAKING_TAG in task["tags"]
            task["breaking_notes"] = breaking_notes(record.get("execution_summary"))
        if loaded:
            source = "orbit"
        else:
            unread = []
    for task in tasks.values():
        if not task["title"]:
            subject = re.sub(r"\s*\(#\d+\)\s*$", "", task["subject"])
            task["title"] = BRACKETED_IDS.sub("", subject).strip() or None

    breaking = [task for task in tasks.values() if task["tagged"] or task["signals"]]
    bump = "minor" if breaking else "patch"
    previous, candidates = next_versions(base)
    reasons = []
    for task in breaking:
        label = task["id"] or f"commit {task['commits'][0]}"
        if task["tagged"]:
            reasons.append(f"{label} is tagged {BREAKING_TAG}")
        if task["signals"]:
            reasons.append(f"{label}: {', '.join(sorted({s['signal'] for s in task['signals']}))}")

    def summary(task):
        return {"id": task["id"], "title": task["title"], "commits": task["commits"],
                "tagged": task["tagged"], "breaking_notes": task["breaking_notes"],
                "signals": [{key: s[key] for key in ("signal", "file", "detail", "commit")}
                            for s in task["signals"]]}

    return {
        "range": f"{base}..{head}",
        "commits": len(commits),
        "task_source": source,
        "tasks_unread": unread,
        "previous_version": previous,
        "bump": bump,
        "next_version": candidates.get(bump),
        "reasons": reasons,
        "signals": signals,
        "breaking": [summary(task) for task in breaking],
        "detected_untagged": [task["id"] or f"commit {task['commits'][0]}"
                              for task in breaking if task["signals"] and not task["tagged"]],
        "tagged_without_signal": [task["id"] for task in breaking
                                  if task["tagged"] and not task["signals"]],
        "changelog_breaking": [bullet for task in breaking for bullet in changelog_bullets(task)],
    }


def render_text(report):
    lines = [f"Range: {report['range']} ({report['commits']} commits; "
             f"task data from {report['task_source']})"]
    if report["task_source"] != "orbit":
        lines.append("  Orbit was not read: breaking-change tags and Breaking: notes are unknown.")
    elif report["tasks_unread"]:
        lines.append("  Orbit could not read " + ", ".join(report["tasks_unread"])
                     + ": their tags and Breaking: notes are unknown.")
    version = f" → {report['next_version']}" if report["next_version"] else ""
    lines.append(f"Bump: {report['bump']}{version}")
    for reason in report["reasons"]:
        lines.append(f"  - {reason}")
    lines.append("")
    lines.append("Breaking candidates:" if report["breaking"] else "Breaking candidates: none")
    for task in report["breaking"]:
        label = task["id"] or f"commit {task['commits'][0]}"
        state = "tagged" if task["tagged"] else "detected, untagged"
        lines.append(f"  {label} [{state}] {task['title'] or ''}".rstrip())
        for found in task["signals"]:
            lines.append(f"    {found['signal']}: {found['detail']} ({found['file']} @ {found['commit']})")
    if report["detected_untagged"]:
        lines.append("")
        lines.append(f"Detected, untagged (tag {BREAKING_TAG} or reject): "
                     + ", ".join(report["detected_untagged"]))
    if report["changelog_breaking"]:
        lines.append("")
        lines.append("### Breaking (draft)")
        lines.append("")
        lines.extend(report["changelog_breaking"])
    return "\n".join(lines) + "\n"


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--range",
                        help="git range A..B (A...B is refused; default: last vX.Y.Z tag..HEAD)")
    parser.add_argument("--repo", default=".", help="repository to survey (default: .)")
    parser.add_argument("--json", action="store_true", help="print the report as JSON")
    parser.add_argument("--offline", action="store_true",
                        help="don't call Orbit; use commit subjects and Orbit-Task trailers without task-store tags or summaries")
    parser.add_argument("--orbit-bin", default="orbit", help="orbit CLI to read tasks with")
    args = parser.parse_args(argv)
    report = survey(args.repo, args.range, args.orbit_bin, args.offline)
    if args.json:
        sys.stdout.write(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
    else:
        sys.stdout.write(render_text(report))
    return 0


if __name__ == "__main__":
    sys.exit(main())

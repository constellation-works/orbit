#!/usr/bin/env python3
"""Fail on whole-tree STD-12 rules and diff-gated findings that a change adds.

scripts/rust-style/check-source-style.py is the shared checker, carried from
constellation-works/rust-cli-template at 7539c089 and brought ahead of it to
STD-12@11 here: R12's mod block (no blank line inside it, but for R20's test modules), R21's `cfg` variants of one type name and R27's four use groups, with a
`--fix` mode.
It reads every tracked Rust file and has no diff mode, and one run over this repository takes minutes. So
this wrapper runs it on two snapshots: this checkout and the merge base of HEAD
and the base revision. A snapshot holds every Rust path and Cargo manifest of its
checkout, so the checker sees the same directories, names and crate roots. The
files that differ between the two carry their text, and so does every untouched
file that says @generated: the checker exempts those by reading their leading
comment, and an empty placeholder would make a generated module look like
handwritten source. The checker's rules are per file and per path, so any other
untouched file reports the same findings on both sides and cancels out.

Diff-gated findings are compared by identity: the file (followed across a
rename), the rule, the message and the text of the line it names, except that
the R12 module-doc boundary finding omits line text. The first findings the
merge base holds for an identity are recorded debt, and each further finding
in this checkout is new. R12, R16, R21, R26 and R27 are also enforced against the whole checkout,
so recorded debt for any of them fails the gate until it is removed. Two moves lose identity,
so a finding the first pass calls new gets a second look against the base
findings no head finding matched:

- a source directory the change moved to a new parent keeps its R1 finding when its
  own name is unchanged; the move is read from the file renames beneath it;
- an R1 finding on an external `mod name;` declaration matches a base finding on
  the same declaration text in another file, covering declarations moved into an
  existing `mod.rs`. Inline modules cannot be matched this way: the declaration
  line alone does not identify their body.

Each base finding is spent once, so a finding with no base counterpart, an edited
declaration, a duplicate of a moved finding or a new name that breaks R1 stays new.
A file whose leading comment says @generated is exempt on both sides, which the
checker enforces.

The base is CI_TEST_BASE when set, else origin/agent-main, then agent-main. As in
check-rust-source-order.py, the compared commit is `git merge-base HEAD <base>`.
A base that cannot be resolved fails the gate rather than passing it.

The checker and the Rust formatter profile are pinned below by sha256. An edit to
either fails this gate; re-pin them only with a reviewed change to the checker or
a re-sync from the template.

An added line that names an item through an inline `crate::` path of three or more
segments after `crate` (`crate::a::b::Item`) fails this gate on its own. The finding
cites this repository's style guard, not an STD-12 rule, until the canon adopts one.
It tells the author to import the item with `use`, or to reach a sibling module
through `super::`. Exempt: a `use` item (including `pub use`), a `pub(in crate::…)`
restriction, a doc comment or other comment, an intra-doc link, a string literal,
a path inside `macro_rules!` or a macro invocation (`path!(…)`), and a same-line
comment `style-guard: inline-crate-path:` whose reason is at least two words.
A single colon immediately before the path does not exempt it, with or without
a following space. A line already at the merge base is not reported, including
when its file is renamed without that line changing.
"""

import contextlib
import difflib
import hashlib
import importlib.util
import os
from collections import Counter
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile


ROOT = Path(__file__).resolve().parents[2]
CHECKER = ROOT / "scripts/rust-style/check-source-style.py"
GENERATED = "@generated"
MODES = ("names", "style")
BASE_BRANCHES = ("refs/remotes/origin/agent-main", "refs/heads/agent-main")
WHOLE_TREE_RULES = frozenset({"R12", "R16", "R21", "R26", "R27"})
# rust-cli-template at 7539c089; the checker adds STD-12@11 R12, R21's cfg variants and STD-12@6 R27.
PINNED = {
    "scripts/rust-style/check-source-style.py": "606a4f8d1809b4e3a88593d66cacd9580e69fc929dd3e3a1b7eb59e604001b1e",
    "scripts/rust-style/source_style/__init__.py": "2bc624b8d3262a97126125910b36e42b3b7abb420dceac5fb63c52583010de83",
    "scripts/rust-style/source_style/fix.py": "849917d8bf560e55c6d411f15c012d28cffd43eeedd28b1f0b9f29d881debbb2",
    "scripts/rust-style/source_style/lex.py": "bb1c4b5e0b7d6b4571793384fe3bff69431374c64f8f47daa336832a3fd58a73",
    "scripts/rust-style/source_style/order.py": "2af2970f3bb5fd5c09ebaba10159bf4c77bffda5706d4a0a772cb4cea8c52e14",
    "scripts/rust-style/source_style/units.py": "50a683c3fd99899e6723c9716318fccea4bbfda83c049e94f4afa94e480de182",
    "scripts/rust-style/source_style/use_order.py": "2cae053929acb51b8874f3769f93b593bd87774e1aff0a498863b623edf7897c",
    "rustfmt.toml": "a72f230180ccfaf10db0b4e339b9d9066d2a678174b3da29cd9c905ee92f2cc3",
    "desktop/rustfmt.toml": "a72f230180ccfaf10db0b4e339b9d9066d2a678174b3da29cd9c905ee92f2cc3",
}
BREACH = re.compile(r"^(?P<path>.+?)(?::(?P<row>\d+))?: (?P<rule>R\d+): (?P<message>.*)$")
SUMMARY = re.compile(r"breach\(es\) of STD-12")


class GateError(Exception):
    """A condition that stops the gate before it can compare findings."""


def git(*args, cwd=ROOT, data=None, text=True, env=None):
    command = args[2] if args[0] == "-c" else args[0]
    try:
        completed = subprocess.run(
            ["git", *args], cwd=cwd, input=data, check=True, capture_output=True, text=text, env=env
        )
    except subprocess.CalledProcessError as error:
        detail = error.stderr.decode(errors="replace") if isinstance(error.stderr, bytes) else error.stderr
        raise GateError(f"git {command} failed: {(detail or '').strip()}") from error
    except OSError as error:
        raise GateError(f"git {command} could not run: {error}") from error
    return completed.stdout


def has_ref(ref):
    return subprocess.run(
        ["git", "rev-parse", "--verify", "--quiet", ref], cwd=ROOT, capture_output=True
    ).returncode == 0


def is_rust(path):
    return path.endswith(".rs") and not path.startswith("target/")


def is_manifest(path):
    return path == "Cargo.toml" or path.endswith("/Cargo.toml")


def verify_pins():
    for relative, digest in PINNED.items():
        path = ROOT / relative
        if not path.is_file():
            raise GateError(f"{relative} is missing; it is pinned by sha256")
        actual = hashlib.sha256(path.read_bytes()).hexdigest()
        if actual != digest:
            raise GateError(
                f"{relative} differs from the pinned copy "
                f"(sha256 {actual}, pinned {digest})"
            )


def resolve_base():
    """The merge base of HEAD and the base revision."""
    revision = os.environ.get("CI_TEST_BASE", "")
    if not revision:
        revision = next((ref for ref in BASE_BRANCHES if has_ref(ref)), "")
    if not revision:
        raise GateError("no base revision: set CI_TEST_BASE or fetch origin/agent-main")
    fork = git("merge-base", "HEAD", revision).strip()
    if not fork:
        raise GateError(f"no merge base between HEAD and {revision}")
    return fork


def renamed_from(fork):
    """Maps each path renamed since the merge base to its path at the merge base."""
    # Stage the delivery tree in isolated Git storage. This includes untracked,
    # non-ignored paths without touching the worktree's index or object store.
    scratch = ROOT / ".orbit/tmp"
    scratch.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix="source-style-index.", dir=scratch) as temp:
        index_path = Path(temp) / "index"
        real_index = Path(git("rev-parse", "--git-path", "index").strip())
        if not real_index.is_absolute():
            real_index = ROOT / real_index
        if real_index.exists():
            shutil.copyfile(real_index, index_path)
        objects = Path(git("rev-parse", "--git-path", "objects").strip())
        if not objects.is_absolute():
            objects = ROOT / objects
        isolated_objects = Path(temp) / "objects"
        isolated_objects.mkdir()
        alternates = [str(objects.resolve())]
        if os.environ.get("GIT_ALTERNATE_OBJECT_DIRECTORIES"):
            alternates.append(os.environ["GIT_ALTERNATE_OBJECT_DIRECTORIES"])
        # Literal pathspecs: an untracked name such as `:notes.txt` or `a*.rs` is one file,
        # not pathspec magic or a glob.
        env = dict(os.environ, GIT_INDEX_FILE=str(index_path),
                   GIT_OBJECT_DIRECTORY=str(isolated_objects),
                   GIT_ALTERNATE_OBJECT_DIRECTORIES=os.pathsep.join(alternates),
                   GIT_LITERAL_PATHSPECS="1")
        # The copied index keeps the real split-index link, and a write under
        # `core.splitIndex` would add a `sharedindex.*` file to the real Git
        # directory. Writing a whole index there leaves that directory untouched.
        whole = ("-c", "core.splitIndex=false")
        # An untracked nested repository without a commit cannot be staged, and its
        # files are not this checkout's sources: stage tracked changes and every
        # untracked file, and leave untracked directories (nested repositories) out.
        git(*whole, "add", "-u", "--", env=env)
        untracked = [
            path
            for path in git("ls-files", "-z", "--others", "--exclude-standard").split("\0")
            if path and not path.endswith("/")
        ]
        if untracked:
            git(*whole, "add", "--pathspec-from-file=-", "--pathspec-file-nul", data="\0".join(untracked), env=env)
        fields = git("diff", "--cached", "--name-status", "-M", "-z", fork, "--", env=env).split("\0")
    mapping = {}
    index = 0
    while index < len(fields):
        if fields[index][:1] in ("R", "C") and index + 2 < len(fields):
            mapping[os.path.normpath(fields[index + 2])] = os.path.normpath(fields[index + 1])
            index += 3
        else:
            index += 2
    return mapping


def moved_directories(mapping):
    """Maps each directory a rename carried to a new parent to its merge-base path.

    A renamed file `old` -> `new` moves the directory `new[:k]` from `old[:-rest]` when
    the rest of the path is the same on both sides and the directory keeps its own
    name. A directory that renames report two different origins is left out.
    """
    found = {}
    ambiguous = set()
    for new, old in mapping.items():
        new_parts, old_parts = new.split(os.sep), old.split(os.sep)
        for kept in range(1, len(new_parts)):
            rest = new_parts[kept:]
            if len(rest) >= len(old_parts) or old_parts[len(old_parts) - len(rest) :] != rest:
                continue
            origin = old_parts[: len(old_parts) - len(rest)]
            if origin[-1] != new_parts[kept - 1]:
                continue
            target = os.sep.join(new_parts[:kept])
            if found.setdefault(target, os.sep.join(origin)) != os.sep.join(origin):
                ambiguous.add(target)
    return {target: origin for target, origin in found.items() if target not in ambiguous}


def generated_at(fork):
    """The merge base's Rust paths whose text contains @generated.

    The checker exempts a file only when its leading comment block says @generated,
    so a file without that text is never exempt and needs no content in a snapshot.
    """
    completed = subprocess.run(
        ["git", "grep", "-z", "-l", "-F", "-e", GENERATED, fork, "--", "*.rs"],
        cwd=ROOT,
        capture_output=True,
        text=True,
    )
    if completed.returncode == 1:
        return set()
    if completed.returncode != 0:
        raise GateError(f"git grep failed: {completed.stderr.strip()}")
    # Each entry is `<fork>:<path>`; the fork is a commit id, which holds no colon.
    return {entry.partition(":")[2] for entry in completed.stdout.split("\0") if entry}


def sources_at_head():
    """This checkout's Rust paths with their blob ids, and its Cargo manifests."""
    listing = git("ls-files", "-z", "--cached", "--others", "--exclude-standard").split("\0")
    present = sorted({path for path in listing if path and (ROOT / path).is_file()})
    rust = [path for path in present if is_rust(path)]
    manifests = [path for path in present if is_manifest(path)]
    hashes = git("hash-object", "--stdin-paths", data="".join(f"{path}\n" for path in rust)).split()
    return dict(zip(rust, hashes)), manifests


def sources_at(fork):
    """The merge base's Rust paths with their blob ids, and its Cargo manifests."""
    rust, manifests = {}, []
    for entry in git("ls-tree", "-r", "-z", fork).split("\0"):
        if not entry:
            continue
        meta, _, path = entry.partition("\t")
        if is_rust(path):
            rust[path] = meta.split()[2]
        elif is_manifest(path):
            manifests.append(path)
    return rust, manifests


@contextlib.contextmanager
def snapshot(rust, manifests, text):
    """A scratch repository holding every path; only the paths in `text` carry content."""
    scratch = ROOT / ".orbit/tmp"
    scratch.mkdir(parents=True, exist_ok=True)
    tree = Path(tempfile.mkdtemp(prefix="source-style.", dir=scratch))
    try:
        git("init", "-q", cwd=tree)
        for path in rust:
            (tree / path).parent.mkdir(parents=True, exist_ok=True)
            (tree / path).write_bytes(text.get(path, b""))
        for path in manifests:
            (tree / path).parent.mkdir(parents=True, exist_ok=True)
            (tree / path).write_bytes(b"")
        yield tree
    finally:
        shutil.rmtree(tree, ignore_errors=True)


def findings_in(tree):
    """(path, row, rule, message) for every finding the checker reports in one snapshot."""
    found = []
    for mode in MODES:
        completed = subprocess.run(
            [sys.executable, "-I", str(CHECKER), mode],
            cwd=tree,
            capture_output=True,
            text=True,
        )
        report = completed.stderr.splitlines()
        if completed.returncode == 0 and "ok (" in completed.stdout:
            continue
        if completed.returncode != 1 or not any(SUMMARY.search(line) for line in report):
            raise GateError(f"the checker failed in {mode} mode:\n{completed.stderr.strip()}")
        for line in report:
            match = BREACH.match(line)
            if match:
                found.append((match["path"], int(match["row"] or 0), match["rule"], match["message"]))
    return found


def whole_tree_findings(paths, manifests):
    """Find whole-tree-gated rules against every current Rust source file."""
    text = {path: (ROOT / path).read_bytes() for path in paths}
    with snapshot(sorted(paths), manifests, text) as tree:
        completed = subprocess.run(
            [sys.executable, "-I", str(CHECKER), "style"],
            cwd=tree,
            capture_output=True,
            text=True,
        )
    report = completed.stderr.splitlines()
    if completed.returncode == 0 and "ok (" in completed.stdout:
        return []
    if completed.returncode != 1 or not any(SUMMARY.search(line) for line in report):
        raise GateError(f"the checker failed in whole-tree style mode:\n{completed.stderr.strip()}")
    findings = []
    for line in report:
        match = BREACH.match(line)
        if match and match["rule"] in WHOLE_TREE_RULES:
            findings.append(
                (match["path"], int(match["row"] or 0), match["rule"], match["message"])
            )
    return findings


def is_module_finding(rule, message):
    return rule == "R1" and message.startswith("module `")


def identify(tree, findings, mapping=None, moved=None):
    """(identity, path, row, other) for each finding, the identity using the merge-base path.

    `other` is the identity a moved finding would have held at the merge base, or None.
    """
    mapping = mapping or {}
    moved = moved or {}
    cache = {}
    identified = []
    for path, row, rule, message in findings:
        text = ""
        if row and not (rule == "R12" and message == "no blank line after the module documentation"):
            if path not in cache:
                try:
                    with open(tree / path, encoding="utf-8") as handle:
                        cache[path] = handle.read().split("\n")
                except OSError:
                    cache[path] = []
            if 0 < row <= len(cache[path]):
                text = cache[path][row - 1].strip()
        # The names mode reports `./src/x.rs` for a root crate; git reports `src/x.rs`.
        identity_path = os.path.normpath(path)
        base_path = mapping.get(identity_path, identity_path)
        other = None
        if rule == "R1" and not row and path.endswith("/") and identity_path in moved:
            other = (moved[identity_path], rule, message, text)
        identified.append(((base_path, rule, message, text), path, row, other))
    return identified


def new_findings(base, head):
    """The head findings beyond the base's count for their identity."""
    recorded = Counter(identity for identity, *_ in base)
    seen = Counter()
    unmatched = []
    for identity, path, row, other in sorted(head, key=lambda item: (item[1], item[2])):
        seen[identity] += 1
        if seen[identity] > recorded[identity]:
            unmatched.append((identity, path, row, other))
    # The base findings no head finding claimed: a moved finding may claim one of them.
    spare = Counter({identity: recorded[identity] - seen[identity] for identity in recorded})
    fresh = []
    for identity, path, row, other in unmatched:
        _, rule, message, text = identity
        if other is not None and spare[other] > 0:
            spare[other] -= 1
            continue
        if is_module_finding(rule, message) and re.match(
            r"(?:pub(?:\([^)]*\))?\s+)?mod\s+(?:r#)?\w+\s*;", text
        ):
            twin = next(
                (key for key, left in spare.items() if left > 0 and key[1:] == identity[1:]), None
            )
            if twin is not None:
                spare[twin] -= 1
                continue
        fresh.append((path, row, rule, message))
    return fresh


# Cite this repository's style guard until the canon adopts the rule; then cite that STD-12 rule.
INLINE_RULE = "style-guard"
# A single colon may sit between a JSON field or a type and the path
# (`"gates":crate::…`, `value:crate::…`), with or without a space. `::` is a
# path separator, so it does not open a new `crate::` root. `$` and `#` keep
# `$crate` and `r#crate` from matching.
CRATE_PATH = re.compile(
    r"(?<![A-Za-z0-9_$#])(?<!::)crate(?:::(?:r#)?[A-Za-z_][A-Za-z0-9_]*){3,}"
)
PUB_IN_BEFORE = re.compile(r"(?:^|[^A-Za-z0-9_])pub[ \t]*\([ \t]*in(?:[ \t\n])*$")
MACRO_INVOCATION = re.compile(r"[ \t]*![ \t\n]*[(\[{]")
# A macro call: a name, `!`, then an opening delimiter. A `!` with no name before it
# (`-> !`, `= ![`, `#![`) is not one.
MACRO_BANG = re.compile(
    r"(?<![A-Za-z0-9_])(?P<name>[A-Za-z_][A-Za-z0-9_]*)[ \t\n]*![ \t\n]*[(\[{]"
)
# A `!` after one of these is unary negation (`return !{ ... }`), not a macro call.
NEGATION_KEYWORDS = frozenset(
    {"box", "break", "else", "if", "in", "match", "return", "while", "yield"}
)
ALLOW = re.compile(r"style-guard:[ \t]*inline-crate-path:[ \t]*(\S(?:.*\S)?)")
USE_WORD = re.compile(r"(?<![A-Za-z0-9_#:])use\b")
MACRO_RULES = re.compile(
    r"(?<![A-Za-z0-9_#:])macro_rules![ \t]*(?:r#)?[A-Za-z_][A-Za-z0-9_]*"
)
_CHECKER = None


def load_checker():
    """The pinned checker module, for the lexer that blanks comments and strings."""
    global _CHECKER
    if _CHECKER is None:
        spec = importlib.util.spec_from_file_location("check_source_style_for_diff", CHECKER)
        if spec is None or spec.loader is None:
            raise GateError(f"cannot load {CHECKER}")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        _CHECKER = module
    return _CHECKER


def added_line_numbers(old_text, new_text):
    """1-based line numbers present in `new_text` and not carried over from `old_text`.

    A line that moves inside the file keeps its text, so it is not added. A rewrite of
    the line is added: the author touched it.
    """
    old_lines = old_text.splitlines()
    new_lines = new_text.splitlines()
    matcher = difflib.SequenceMatcher(a=old_lines, b=new_lines, autojunk=False)
    added = []
    for tag, _i1, _i2, j1, j2 in matcher.get_opcodes():
        if tag in ("insert", "replace"):
            added.extend(range(j1 + 1, j2 + 1))
    return added


def blanked_source(source):
    """Lexer lines and the source with comments and string contents turned into spaces."""
    lines, _literals = load_checker().lex(source)
    parts = []
    for line in lines:
        if len(line.code) != len(line.text):
            raise GateError("the style lexer did not keep one column per source character")
        parts.append("".join(line.code))
    return lines, "\n".join(parts)


def use_spans(text):
    """`[start, end)` spans of `use` items in blanked source, through the semicolon."""
    spans = []
    opaque_spans = macro_invocation_spans(text) + macro_rules_spans(text)
    for found in USE_WORD.finditer(text):
        if in_spans(opaque_spans, found.start()):
            continue
        depth = 0
        end = len(text)
        index = found.end()
        while index < len(text):
            char = text[index]
            if char == "{":
                depth += 1
            elif char == "}":
                if depth == 0:
                    end = index
                    break
                depth -= 1
            elif char == ";" and depth == 0:
                end = index + 1
                break
            index += 1
        spans.append((found.start(), end))
    return spans


def macro_invocation_spans(text):
    """`[start, end)` spans of macro invocations in blanked source.

    A `!` that is an operator (`-> !`, `return !{`, `= ![`) opens no macro body, so a `use`
    inside it stays an item.
    """
    spans = []
    closing_for = {"(": ")", "[": "]", "{": "}"}
    closing = set(closing_for.values())
    for found in MACRO_BANG.finditer(text):
        if found.group("name") in NEGATION_KEYWORDS:
            continue
        opener = text[found.end() - 1]
        stack = [closing_for[opener]]
        cursor = found.end()
        while cursor < len(text) and stack:
            char = text[cursor]
            if char in closing_for:
                stack.append(closing_for[char])
            elif char in closing and char == stack[-1]:
                stack.pop()
            cursor += 1
        if not stack:
            spans.append((found.start(), cursor))
    return spans


def macro_rules_spans(text):
    """`[start, end)` spans of `macro_rules!` bodies in blanked source.

    A path written there is resolved at the expansion site, so it has to stay qualified.
    """
    spans = []
    closing = {"{": "}", "(": ")", "[": "]"}
    for found in MACRO_RULES.finditer(text):
        index = found.end()
        while index < len(text) and text[index] in " \t\n":
            index += 1
        if index >= len(text) or text[index] not in closing:
            continue
        opener = text[index]
        closer = closing[opener]
        depth = 0
        cursor = index
        while cursor < len(text):
            char = text[cursor]
            if char == opener:
                depth += 1
            elif char == closer:
                depth -= 1
                if depth == 0:
                    spans.append((index, cursor + 1))
                    break
            cursor += 1
    return spans


def in_spans(spans, index):
    return any(start <= index < end for start, end in spans)


def line_suppressed(line):
    """True when the line carries `style-guard: inline-crate-path:` and a two-word reason."""
    for kind, text in line.comments:
        if kind not in ("line", "block"):
            continue
        if kind == "block" and text.rstrip().endswith("*/"):
            text = text.rstrip()[:-2]
        match = ALLOW.search(text)
        if match and len(match.group(1).split()) >= 2:
            return True
    return False


def row_of(lines, offset):
    row = 1
    for index, line in enumerate(lines):
        if line.start <= offset:
            row = index + 1
        else:
            break
    return row


def inline_message(path_text):
    return (
        f"inline `{path_text}` names an item; import it with `use`, "
        f"or reach a sibling module through `super::` "
        f"(this repository's style guard)"
    )


def inline_path_findings(path, source, added_rows):
    """Findings for inline `crate::` paths on the 1-based lines in `added_rows`."""
    if "crate::" not in source or not added_rows:
        return []
    lines, blanked = blanked_source(source)
    uses = use_spans(blanked)
    macros = macro_rules_spans(blanked)
    findings = []
    for found in CRATE_PATH.finditer(blanked):
        if in_spans(uses, found.start()) or in_spans(macros, found.start()):
            continue
        if PUB_IN_BEFORE.search(blanked[: found.start()]):
            continue
        if MACRO_INVOCATION.match(blanked[found.end() :]):
            continue
        row = row_of(lines, found.start())
        if row not in added_rows:
            continue
        if line_suppressed(lines[row - 1]):
            continue
        findings.append(
            (path, row, INLINE_RULE, inline_message(source[found.start() : found.end()]))
        )
    return findings


def blob_text(blob):
    try:
        return git("cat-file", "blob", blob, text=False).decode("utf-8")
    except UnicodeDecodeError as error:
        raise GateError(f"blob {blob} is not utf-8: {error}") from error


def inline_crate_paths(head_blobs, base_blobs, mapping):
    """Inline `crate::` paths on lines this checkout adds against the merge base."""
    findings = []
    for path, blob in sorted(head_blobs.items()):
        old_blob = base_blobs.get(mapping.get(path, path))
        if old_blob == blob:
            continue
        try:
            new_bytes = (ROOT / path).read_bytes()
        except OSError as error:
            raise GateError(f"cannot read {path}: {error}") from error
        if b"crate::" not in new_bytes:
            continue
        try:
            new_text = new_bytes.decode("utf-8")
        except UnicodeDecodeError as error:
            raise GateError(f"{path} is not utf-8: {error}") from error
        old_text = blob_text(old_blob) if old_blob is not None else ""
        added = set(added_line_numbers(old_text, new_text))
        if not any(
            "crate::" in line
            for number, line in enumerate(new_text.splitlines(), 1)
            if number in added
        ):
            continue
        findings.extend(inline_path_findings(path, new_text, added))
    return findings


def main():
    try:
        verify_pins()
        fork = resolve_base()
        mapping = renamed_from(fork)
        head_blobs, head_manifests = sources_at_head()
        base_blobs, base_manifests = sources_at(fork)
        changed_head = sorted(path for path in head_blobs if base_blobs.get(path) != head_blobs[path])
        changed_base = sorted(path for path in base_blobs if head_blobs.get(path) != base_blobs[path])
        # Unchanged generated files: the same blob on both sides, so both snapshots carry it.
        generated = {
            path: git("cat-file", "blob", base_blobs[path], text=False)
            for path in generated_at(fork)
            if path in base_blobs and head_blobs.get(path) == base_blobs[path]
        }
        with snapshot(
            sorted(head_blobs),
            head_manifests,
            {**generated, **{path: (ROOT / path).read_bytes() for path in changed_head}},
        ) as tree:
            head = identify(tree, findings_in(tree), mapping, moved_directories(mapping))
        changed_base_text = {
            path: git("cat-file", "blob", base_blobs[path], text=False) for path in changed_base
        }
        with snapshot(sorted(base_blobs), base_manifests, {**generated, **changed_base_text}) as tree:
            base = identify(tree, findings_in(tree))
    except (GateError, OSError) as error:
        print(f"source-style diff: {error}", file=sys.stderr)
        return 1

    fresh = new_findings(base, head)
    try:
        whole_tree = whole_tree_findings(head_blobs, head_manifests)
        inline = inline_crate_paths(head_blobs, base_blobs, mapping)
    except (GateError, OSError) as error:
        print(f"source-style diff: {error}", file=sys.stderr)
        return 1
    short = fork[:12]
    if fresh or whole_tree or inline:
        breaches = sorted(
            set(fresh + whole_tree + inline),
            key=lambda finding: (finding[0], finding[1] or 0, finding[2], finding[3]),
        )
        for path, row, rule, message in breaches:
            where = f"{path}:{row}" if row else path
            print(f"{where}: {rule}: {message}", file=sys.stderr)
        if whole_tree:
            print(
                f"source-style diff: {len(whole_tree)} whole-tree STD-12 finding(s) "
                f"for {', '.join(sorted(WHOLE_TREE_RULES))}",
                file=sys.stderr,
            )
        if fresh:
            print(
                f"source-style diff: {len(fresh)} new STD-12 finding(s) against {short}; "
                "recorded debt is in docs/design/architecture-restructure/4_decisions.md",
                file=sys.stderr,
            )
        if inline:
            print(
                f"source-style diff: {len(inline)} new inline crate path(s) against {short}",
                file=sys.stderr,
            )
        return 1
    print(f"source-style diff: no new findings against {short} in {len(changed_head)} changed Rust file(s)")
    return 0


if __name__ == "__main__":
    sys.exit(main())

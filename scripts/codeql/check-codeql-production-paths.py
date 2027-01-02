#!/usr/bin/env python3
"""Fail closed when Linux CodeQL would miss a production Rust source.

This is a lexical guard, not a Rust compiler. It reports a production file that
a paths-ignore pattern hides, and a production module under crates/ or desktop/
that Linux does not compile, which makes the local extraction incomplete. Module
reachability and cfg evaluation come from the portability scanner; unknown cfgs
such as features count as possibly enabled. A path that a paths-ignore
pattern hides passes only when it is a Cargo test, example or bench target (a
`tests`, `examples` or `benches` directory directly under a directory holding a
Cargo.toml), or when a `mod` declaration proves it test-only: a direct
cfg(test) or cfg(feature = "test-support"), or a composite such as
cfg(all(test, unix)) in which that predicate is a required conjunct. A module
declared inside a test-only module inherits the proof. The one explicitly
named macOS-only production module is allowed only with its direct cfg gate.
A directory named
`tests` inside `src/` proves nothing by its name. Any other gate must use a
non-excluded filename instead.
"""

import importlib.util
from pathlib import Path
import re
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[2]
DARWIN_MODULE = Path("crates/orbit-common/src/process/identity/darwin.rs")
SOURCE_DIRECTORIES = ("crates", "desktop")
spec = importlib.util.spec_from_file_location(
    "check_windows_portability",
    Path(__file__).resolve().parents[1] / "portability" / "check-windows-portability.py")
scanner = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = scanner
spec.loader.exec_module(scanner)


def ignore_patterns(root):
    """Read the same top-level block-list layout the local extractor accepts."""
    patterns = []
    seen = False
    active = False
    for line in (root / ".github/codeql/codeql-config.yml").read_text().splitlines():
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        if line.startswith("paths-ignore:"):
            if seen or not re.fullmatch(r"paths-ignore:\s*(?:#.*)?", line):
                raise ValueError("paths-ignore must be one top-level block list")
            seen = active = True
        elif active:
            if not line[0].isspace():
                active = False
                continue
            match = re.fullmatch(r'''\s+-\s+(?:"([^"\\]+)"|'([^']+)'|([^\s#]+))\s*(?:#.*)?''', line)
            if not match:
                raise ValueError(f"unsupported paths-ignore entry: {line.strip()}")
            pattern = next(value for value in match.groups() if value is not None)
            # CodeQL supports * and **; ** must occupy an entire component.
            if any(c in pattern for c in "?[]\\") or any(
                "**" in part and part != "**" for part in pattern.split("/")
            ):
                raise ValueError(f"unsupported paths-ignore pattern: {pattern}")
            patterns.append(pattern)
    if not seen or not patterns:
        raise ValueError("paths-ignore must be a non-empty top-level block list")
    return patterns


def matches(path, pattern):
    components = pattern.split("/")
    expression = ""
    for index, component in enumerate(components):
        last = index == len(components) - 1
        if component == "**":
            expression += ".*" if last else "(?:[^/]+/)*"
        else:
            expression += re.escape(component).replace(r"\*", "[^/]*")
            if not last:
                expression += "/"
    return re.fullmatch(expression, path.as_posix()) is not None


def tokens(source):
    """Keep literals atomic and discard comments, including nested blocks."""
    index = 0
    token = re.compile(r'''(?:br|cr|r)\#*"|"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\\n])'|r\#[A-Za-z_]\w*|[A-Za-z_]\w*|\S''', re.DOTALL)
    while index < len(source):
        if source[index].isspace():
            index += 1
        elif source.startswith("//", index):
            end = source.find("\n", index)
            index = len(source) if end < 0 else end + 1
        elif source.startswith("/*", index):
            depth = 1
            index += 2
            while depth and index < len(source):
                if source.startswith("/*", index):
                    depth += 1
                    index += 2
                elif source.startswith("*/", index):
                    depth -= 1
                    index += 2
                else:
                    index += 1
        else:
            match = token.match(source, index)
            if match is None:
                raise ValueError("cannot tokenize Rust source")
            value = match[0]
            index = match.end()
            if re.fullmatch(r'(?:br|cr|r)\#*"', value):
                terminator = '"' + "#" * value.count("#")
                end = source.find(terminator, index)
                if end < 0:
                    raise ValueError("unterminated Rust raw string")
                index = end + len(terminator)
                value = "<raw-string>"
            yield value


def declarations(source):
    items = list(tokens(source))
    attributes = []
    index = 0
    while index < len(items):
        if items[index:index + 2] == ["#", "["]:
            start = index + 2
            index = start
            depth = 1
            while index < len(items) and depth:
                if items[index] == "[":
                    depth += 1
                elif items[index] == "]":
                    depth -= 1
                index += 1
            attributes.append(items[start:index - 1])
            continue
        if items[index] == "pub":
            index += 1
            if index < len(items) and items[index] == "(":
                while index < len(items) and items[index] != ")":
                    index += 1
                index += 1
            continue
        if items[index] == "mod" and index + 2 < len(items) and items[index + 2] == ";":
            yield items[index + 1].removeprefix("r#"), attributes
        attributes = []
        index += 1


def requires_test(predicate):
    """Whether a cfg predicate (token list) holds only when the crate builds tests."""
    if predicate in (["test"], ["feature", "=", '"test-support"']):
        return True
    if len(predicate) < 3 or predicate[1] != "(" or predicate[-1] != ")":
        return False
    if predicate[0] not in ("all", "any"):
        return False
    arguments, depth, start = [], 0, 2
    for index in range(2, len(predicate) - 1):
        if predicate[index] == "(":
            depth += 1
        elif predicate[index] == ")":
            depth -= 1
        elif predicate[index] == "," and depth == 0:
            arguments.append(predicate[start:index])
            start = index + 1
    arguments.append(predicate[start:len(predicate) - 1])
    arguments = [argument for argument in arguments if argument]
    if not arguments:
        return False
    check_arguments = any if predicate[0] == "all" else all
    return check_arguments(requires_test(argument) for argument in arguments)


def proves_test_only(attributes):
    return any(a[:2] == ["cfg", "("] and a[-1] == ")" and requires_test(a[2:-1]) for a in attributes)


def cargo_target(root, path):
    """Whether `path` lies in a crate's top-level tests/, examples/ or benches/."""
    for index, part in enumerate(path.parts[:-1]):
        if part in ("tests", "examples", "benches") and (root / Path(*path.parts[:index]) / "Cargo.toml").is_file():
            return True
    return False


def test_only(root, path, visited=frozenset()):
    visited = visited | {path}
    directory = path.parent
    owners = {directory / name for name in ("mod.rs", "lib.rs", "main.rs")}
    if directory.name:
        owners.add(directory.with_suffix(".rs"))
    if path.name == "mod.rs":
        owners.update(directory.parent / name for name in ("mod.rs", "lib.rs", "main.rs"))
        if directory.parent.name:
            owners.add(directory.parent.with_suffix(".rs"))
    gates = []
    for owner in sorted(owners):
        if owner in visited or not (root / owner).is_file():
            continue
        for name, attributes in declarations((root / owner).read_text()):
            explicit = [a[2] for a in attributes if len(a) == 3 and a[:2] == ["path", "="]]
            if explicit:
                targets = [owner.parent / value.strip('"') for value in explicit]
                relevant = path in targets
            else:
                base = owner.parent if owner.name in ("mod.rs", "lib.rs", "main.rs") else owner.with_suffix("")
                relevant = path in (base / f"{name}.rs", base / name / "mod.rs")
            if relevant:
                # A module declared inside a test-only module is test-only too.
                gates.append(proves_test_only(attributes) or test_only(root, owner, visited))
    # An unrecognized owner or any production declaration fails closed.
    return bool(gates) and all(gates)


def uncompiled_on_linux(root):
    """Files that no Linux-enabled module chain from a crate root compiles."""
    root = root.resolve()
    sources, reachable = scanner.scan(root, "linux", SOURCE_DIRECTORIES)
    compiled = {context.path for context in reachable if sources[context].compiled}
    return {context.path.relative_to(root) for context in sources if context.path not in compiled}


def check(root):
    patterns = ignore_patterns(root)
    listing = subprocess.run(
        ["git", "ls-files", "-z", "--cached", "--others", "--exclude-standard", "--", "*.rs"],
        cwd=root, check=True, capture_output=True,
    )
    uncompiled = uncompiled_on_linux(root)
    errors = []
    for name in sorted(set(listing.stdout.decode().split("\0")) - {""}):
        path = Path(name)
        if not (root / path).is_file() or cargo_target(root, path):
            continue
        excluded = [pattern for pattern in patterns if matches(path, pattern)]
        if path == DARWIN_MODULE and excluded == [path.as_posix()]:
            owner = root / path.parent / "mod.rs"
            gates = [attributes for name, attributes in declarations(owner.read_text()) if name == "darwin"]
            macos = ["cfg", "(", "target_os", "=", '"macos"', ")"]
            if gates and all(macos in attributes for attributes in gates):
                continue
        if (excluded or path in uncompiled) and not test_only(root, path):
            errors.extend(f"{path}: production Rust source matches CodeQL paths-ignore pattern {pattern}" for pattern in excluded)
            # An excluded file is not extracted, so only its exclusion matters.
            if not excluded:
                errors.append(f"{path}: production Rust module is not compiled on Linux; gate its items, not the module")
    return errors


def main():
    try:
        errors = check(ROOT)
        if errors:
            print("\n".join(errors), file=sys.stderr)
            return 1
        print("CodeQL production paths: Linux compiles and analyzes every production module but the named macOS one")
        return 0
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"CodeQL production paths: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Fail when a crate manifest declares a dependency its own sources never use.

A declaration counts as used when its import name (the table key with `-`
read as `_`) appears as a path (`name::`), as `use name`, or as
`extern crate name` in the sources that section links against:

- [dependencies]: src/. A normal dependency that only test targets use is
  reported as misplaced and belongs in [dev-dependencies].
- [dev-dependencies]: src/, tests/, benches/ and examples/.
- [build-dependencies]: build.rs.

[target.*] tables follow the same rules. A [workspace.dependencies] entry that
no member declares is reported as orphaned. A dependency kept only to enable a
feature goes in FEATURE_ONLY with its reason. A dependency kept only to fix the
version of a crate that another dependency brings in goes in VERSION_ONLY with
its reason, and its declaration must be an exact version (`=x.y.z`).

Usage: check-unused-dependencies.py [repo_root]
"""

import pathlib
import re
import sys
import tomllib


# (crate, dependency) pairs declared only to enable a feature. Each needs a
# reason. A stale entry (undeclared, or now referenced) fails the check.
FEATURE_ONLY = {}

# (crate, dependency) pairs declared only to fix a version. The same rules
# apply, and a declaration that is not one exact version fails: it fixes
# nothing.
VERSION_ONLY = {
    ("orbit-exec", "cw-base"): "error kinds of the sandbox code that cw-sandbox brings in",
    ("orbit-exec", "cw-fs"): "file access of the sandbox code that cw-sandbox brings in",
    ("orbit-exec", "cw-supervise"): "process control of the sandbox code that cw-sandbox brings in",
}
EXACT_VERSION = re.compile(r"=\s*\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?")

KEPT = {"FEATURE_ONLY": FEATURE_ONLY, "VERSION_ONLY": VERSION_ONLY}

SECTIONS = ("dependencies", "dev-dependencies", "build-dependencies")
SCOPES = {
    "dependencies": ("src",),
    "dev-dependencies": ("src", "tests", "benches", "examples"),
    "build-dependencies": ("build.rs",),
}
TEST_SCOPE = ("tests", "benches", "examples")
REFERENCE_PATTERNS = tuple(re.compile(pattern) for pattern in (
    r"(?<!\w)(\w+)::", r"\buse\s+(\w+)\b", r"\bextern\s+crate\s+(\w+)\b",
))


def rust_sources(crate_dir, scope):
    for entry in scope:
        path = crate_dir / entry
        if path.is_file():
            yield path
        elif path.is_dir():
            yield from path.rglob("*.rs")


def referenced_names(source):
    # Separate scans preserve overlapping matches (including comment prose),
    # just as each declaration's original alternation did.
    return {match[1] for pattern in REFERENCE_PATTERNS for match in pattern.finditer(source)}


def declarations(manifest):
    data = tomllib.loads(manifest.read_text())
    tables = [(section, section, data.get(section, {})) for section in SECTIONS]
    for target, groups in data.get("target", {}).items():
        for section in SECTIONS:
            label = f"target.{target}.{section}"
            tables.append((label, section, groups.get(section, {})))
    return tables


def fixes_version(declaration):
    version = declaration.get("version", "") if isinstance(declaration, dict) else declaration
    return EXACT_VERSION.fullmatch(version.strip()) is not None


def check_crate(crate_dir, problems, used_kept, declared_names):
    crate = crate_dir.name
    manifest = crate_dir / "Cargo.toml"
    # A file can belong to both normal and dev scopes, and many declarations
    # search it. Read it once within this check; later invocations read afresh.
    source_names = {}
    scope_names = {}

    def references_for(scope):
        if scope not in scope_names:
            references = set()
            for path in rust_sources(crate_dir, scope):
                if path not in source_names:
                    source_names[path] = referenced_names(path.read_text())
                references.update(source_names[path])
            scope_names[scope] = references
        return scope_names[scope]

    for label, section, table in declarations(manifest):
        for dependency, declaration in table.items():
            declared_names.add((crate, dependency))
            scope = SCOPES[section]
            key = (crate, dependency)
            name = dependency.replace("-", "_")
            kept = next((kept for kept, pairs in KEPT.items() if key in pairs), None)
            if kept:
                used_kept.add((kept, key))
                if name in references_for(scope):
                    problems.append(
                        f"{manifest}: {label}.{dependency} is referenced now; remove its {kept} entry"
                    )
                elif kept == "VERSION_ONLY" and not fixes_version(declaration):
                    problems.append(
                        f"{manifest}: {label}.{dependency} is kept to fix a version; "
                        "declare it here as an exact version (=x.y.z)"
                    )
                continue
            if name in references_for(scope):
                continue
            if section == "dependencies" and name in references_for(TEST_SCOPE):
                problems.append(
                    f"{manifest}: {label}.{dependency} is used only by test targets; "
                    "move it to [dev-dependencies]"
                )
            else:
                problems.append(f"{manifest}: {label}.{dependency} is unused; remove it")


def check_workspace(root):
    problems = []
    used_kept = set()
    declared_names = set()
    crate_dirs = sorted(path for path in (root / "crates").glob("*") if (path / "Cargo.toml").is_file())
    for crate_dir in crate_dirs:
        check_crate(crate_dir, problems, used_kept, declared_names)

    for kept, pairs in KEPT.items():
        for crate, dependency in sorted(pairs):
            if (kept, (crate, dependency)) not in used_kept:
                problems.append(f"{kept} entry {crate}/{dependency} matches no declaration; remove it")

    workspace_manifest = root / "Cargo.toml"
    if workspace_manifest.is_file():
        workspace = tomllib.loads(workspace_manifest.read_text()).get("workspace", {})
        member_names = {dependency for _, dependency in declared_names}
        for dependency in workspace.get("dependencies", {}):
            if dependency not in member_names:
                problems.append(
                    f"{workspace_manifest}: [workspace.dependencies] {dependency} is declared by no member; remove it"
                )
    return problems


def main(argv):
    root = pathlib.Path(argv[1]) if len(argv) > 1 else pathlib.Path(__file__).resolve().parents[2]
    problems = check_workspace(root)
    for problem in problems:
        print(problem)
    if problems:
        return 1
    print("unused dependency guard passed")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))

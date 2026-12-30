#!/usr/bin/env python3
"""Fail when a guard or self-test that ci-guardrails.sh launches builds scratch in the checkout.

`docs/standards/check.sh` walks the whole checkout beside those scripts and fails when a
directory vanishes during the walk. Scratch belongs under `SCRATCH_ROOT` from
`guard_scratch.py`, or a plain `mktemp`/`tempfile` call, whose TMPDIR both lanes set.

The check reads source text and runs nothing. It covers each launched `test-*` and
`check-*` script, the test, regression and fixture modules they load, and the `test-*`
scripts a shell suite runs. In Python it follows paths derived from `__file__` or
ORBIT_SCRATCH_DIR through names, `/` and `Path` calls, and reports one that:

- names `.orbit/tmp`; or
- is created or removed as a directory (`mkdir`, `rmtree`, `tempfile` with `dir=`).

In shell it does the same for variables derived from `$0` or BASH_SOURCE. A path that
reaches a function through a parameter is not followed, except that `dir=` with a literal
`.orbit/tmp` is always reported.
"""

import ast
from pathlib import Path
import re
import sys


ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"
HINT = "build it under SCRATCH_ROOT from scripts/ci/guard_scratch.py"
LAUNCHED_RE = re.compile(
    r'^[ \t]*(?:\w+="[^"\n]*"[ \t]+)?'
    r'(?:run_guard|run_exclusive_guard|start_waiting_guard|run_phase[ \t]+\S+(?:[ \t]+run_lowered)?)[ \t]+'
    r'"\$repo_root/scripts/((?:[\w-]+/)*(?:test|check)-[\w.-]+\.(?:py|sh))"', re.MULTILINE)
# Python in a shell heredoc loads modules too, so both languages share these.
LOADED_RE = re.compile(r'^[ \t]*(?:from|import)[ \t]+([a-z][\w.]*)|with_name\("(\w+)\.py"\)', re.MULTILINE)
SUPPORT_MODULE_RE = re.compile(r"test|regression|fixture")
NESTED_SUITE_RE = re.compile(r'\$\{?\w+\}?/scripts/((?:[\w-]+/)*test-[\w.-]+\.(?:py|sh))')

TEMPORARY_DIRECTORY = {"TemporaryDirectory", "mkdtemp"}
DIRECTORY_METHODS = {"mkdir", "rmdir"}
DIRECTORY_FUNCTIONS = {"mkdir", "makedirs", "rmdir", "removedirs", "rmtree"}
PATH_FUNCTIONS = {"Path", "str", "join", "dirname", "abspath", "realpath", "fspath"}
PATH_METHODS = {"resolve", "absolute", "joinpath", "with_name", "expanduser"}
# A name imported from another module is taken by its conventional name.
IMPORTED_CHECKOUT = {"ROOT", "REPO_ROOT", "CHECKOUT"}
SCOPES = (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)


def called_name(call):
    function = call.func
    return getattr(function, "attr", None) or getattr(function, "id", None)


def names_scratch(expression):
    """Whether literal path components name `.orbit/tmp`, including inside Path()."""
    def parts(node):
        if isinstance(node, ast.BinOp) and isinstance(node.op, ast.Div):
            yield from parts(node.left)
            yield from parts(node.right)
        elif isinstance(node, ast.Call) and called_name(node) == "Path":
            for argument in node.args:
                yield from parts(argument)
        else:
            yield str(node.value) if isinstance(node, ast.Constant) else "*"

    return re.search(r"(^|/)\.orbit/tmp(/|$)", "/".join(parts(expression))) is not None


class PythonScan:
    """Report checkout scratch in one module. Each scope maps its names to "holds a checkout path"."""

    def __init__(self, tree):
        self.scopes = [{"__file__": True}]
        self.lines = set()
        self.scan(tree)

    def in_checkout(self, node):
        if isinstance(node, ast.Name):
            return next((scope[node.id] for scope in reversed(self.scopes) if node.id in scope), False)
        if isinstance(node, ast.BinOp):
            return isinstance(node.op, ast.Div) and self.in_checkout(node.left)
        if isinstance(node, ast.Attribute):
            return node.attr in ("parent", "parents") and self.in_checkout(node.value)
        if isinstance(node, ast.Subscript):
            return self.is_scratch_variable(node.slice) or self.in_checkout(node.value)
        if isinstance(node, ast.IfExp):
            return self.in_checkout(node.body) or self.in_checkout(node.orelse)
        if isinstance(node, ast.BoolOp):
            return any(map(self.in_checkout, node.values))
        if isinstance(node, ast.JoinedStr):
            first = node.values[0] if node.values else None
            return isinstance(first, ast.FormattedValue) and self.in_checkout(first.value)
        if isinstance(node, ast.Call):
            name = called_name(node)
            if name in ("get", "getenv"):
                return any(map(self.is_scratch_variable, node.args[:1]))
            if name in PATH_METHODS and isinstance(node.func, ast.Attribute) and self.in_checkout(node.func.value):
                return True
            return name in PATH_FUNCTIONS and any(map(self.in_checkout, node.args[:1]))
        return False

    @staticmethod
    def is_scratch_variable(node):
        return isinstance(node, ast.Constant) and node.value == "ORBIT_SCRATCH_DIR"

    def scan(self, scope):
        """Settle the scope's own names first, then report its statements and enter nested scopes."""
        own, nested, pending = [], [], list(ast.iter_child_nodes(scope))
        while pending:
            node = pending.pop()
            if isinstance(node, SCOPES):
                nested.append(node)
            else:
                own.append(node)
                pending.extend(ast.iter_child_nodes(node))
        names = {node.id: False for node in own if isinstance(node, ast.Name) and isinstance(node.ctx, ast.Store)}
        names.update({node.arg: False for node in own if isinstance(node, ast.arg)})
        names.update({alias.asname or alias.name: alias.name in IMPORTED_CHECKOUT
                      for node in own if isinstance(node, ast.ImportFrom) for alias in node.names})
        if isinstance(scope, ast.Module):
            self.scopes[0].update(names)
        else:
            self.scopes.append(names)
        assignments = [node for node in own if isinstance(node, (ast.Assign, ast.AnnAssign))]
        changed = True
        while changed:
            changed = False
            for node in assignments:
                if self.in_checkout(node.value):
                    targets = node.targets if isinstance(node, ast.Assign) else [node.target]
                    for target in targets:
                        if isinstance(target, ast.Name) and not self.scopes[-1][target.id]:
                            self.scopes[-1][target.id] = changed = True
        for node in own:
            if self.uses_checkout_scratch(node):
                self.lines.add(node.lineno)
        for node in nested:
            self.scan(node)
        if not isinstance(scope, ast.Module):
            self.scopes.pop()

    def uses_checkout_scratch(self, node):
        if isinstance(node, ast.BinOp):
            return names_scratch(node) and self.in_checkout(node)
        if not isinstance(node, ast.Call):
            return False
        name = called_name(node)
        if name in TEMPORARY_DIRECTORY:
            parents = [keyword.value for keyword in node.keywords if keyword.arg == "dir"] + node.args[2:3]
            return any(names_scratch(parent) or self.in_checkout(parent) for parent in parents)
        if name in DIRECTORY_METHODS and isinstance(node.func, ast.Attribute) and self.in_checkout(node.func.value):
            return True
        return name in DIRECTORY_FUNCTIONS and any(map(self.in_checkout, node.args[:1]))


def shell_lines(text):
    """Line numbers where a shell script uses checkout scratch."""
    lines = [(number, line) for number, line in enumerate(text.splitlines(), 1)
             if not line.lstrip().startswith("#")]
    checkout = set()
    changed = True
    while changed:
        changed = False
        for _, line in lines:
            match = re.match(r"\s*(?:(?:export|local|readonly)\s+)?(\w+)=(.*)", line)
            if match and match[1] not in checkout and (
                    re.search(r"dirname[^|;]*(?:\$\{?0|BASH_SOURCE)|--show-toplevel", match[2])
                    or any(re.match(rf'"?(?:\$\(cd "?)?\$\{{?{name}\b', match[2]) for name in checkout)):
                checkout.add(match[1])
                changed = True
    if not checkout:
        return set()
    variable = r"\$\{?(?:" + "|".join(sorted(checkout)) + r")\}?"
    scratch = re.compile(rf'{variable}/\.orbit/tmp\b|\b(?:mkdir|mktemp|rmdir)(?:\s+-\S+)*\s+"?{variable}(?!\w)')
    return {number for number, line in lines if scratch.search(line)}


def loaded_scripts(path, text):
    """The test-support modules and nested suites that a script loads or runs."""
    for match in LOADED_RE.finditer(text):
        name = match[1] or match[2]
        if SUPPORT_MODULE_RE.search(name):
            relative = name.replace(".", "/") + ".py"
            yield from (found for found in (path.parent / relative, *SCRIPTS.glob(f"*/{relative}"))
                        if found.is_file())
    if path.suffix == ".sh":
        yield from (found for found in (SCRIPTS / relative for relative in NESTED_SUITE_RE.findall(text))
                    if found.is_file())


def main() -> int:
    """Report each use as `path:line`; return 1 when there is one or nothing was found to check."""
    launched = LAUNCHED_RE.findall((SCRIPTS / "ci/ci-guardrails.sh").read_text(encoding="utf-8"))
    if not any(Path(relative).name.startswith("test-") for relative in launched):
        print("self-test scratch: found no self-test in scripts/ci/ci-guardrails.sh", file=sys.stderr)
        return 1
    pending = [SCRIPTS / relative for relative in launched]
    seen, findings = set(), []
    while pending:
        path = pending.pop()
        if path in seen:
            continue
        seen.add(path)
        text = path.read_text(encoding="utf-8")
        lines = shell_lines(text) if path.suffix == ".sh" else PythonScan(ast.parse(text, str(path))).lines
        findings.extend((path.relative_to(ROOT).as_posix(), line) for line in lines)
        pending.extend(loaded_scripts(path, text))
    for relative, line in sorted(findings):
        print(f"{relative}:{line}: scratch inside the checkout, which docs/standards/check.sh "
              f"walks meanwhile; {HINT}", file=sys.stderr)
    if findings:
        return 1
    print(f"self-test scratch guard passed ({len(seen)} scripts)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

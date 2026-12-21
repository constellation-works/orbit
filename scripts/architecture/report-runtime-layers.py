#!/usr/bin/env python3
"""Report the lowest runtime layer each function that takes the runtime reaches.

The runtime is four layers (docs/design/architecture-restructure/2_design.md
§4): Base, Stored, Host and Run, each holding the one below. A flow should
name the lowest layer it needs. This report lists every non-test function
under crates/*/src that takes the runtime, the type it declares and the
lowest layer its calls reach, so a narrowing change and its reviewer work
from the same list.

  report-runtime-layers.py                 every function, then the summary
  report-runtime-layers.py --summary       the summary only
  report-runtime-layers.py --reaches Base  only functions and structs that reach that layer
  report-runtime-layers.py --narrowable    only functions and structs declared above what they reach
  report-runtime-layers.py --json          the functions and structs as JSON

A line reads `path:line name declares=<type> reaches=<layer> [via …]`. The
layers, lowest first, are Base, Stored, Host, Run and Whole. Whole is the
whole runtime: a field of the `OrbitRuntime` wrapper or of the kernel outside
the layers, or a use this script cannot follow. `via` names up to three of the
uses that reach the reported layer and counts the rest.

How a function's layer is found. Each use of its runtime parameter (or `self`
in a kernel method) is read from the source:

- a layer accessor (`rt.base()`, `rt.stored()`, `rt.host()`, `rt.run()`)
  reaches that layer;
- a method call reaches what the kernel method of that name reaches (the
  highest, when a trait implemented for the runtime has one too);
- passing the runtime to a function reaches what that function reaches. Calls
  are followed by name, narrowed by the argument's type, the call's path and
  the file's `use` declarations; when several functions still match, the
  highest counts;
- building a struct that holds the runtime (a port in `app/port.rs` is one)
  reaches the highest layer any function of that struct reaches through the
  held runtime, so calls through a port binding are followed;
- a trait method and its implementations share one layer, the highest of them;
- a method this script cannot name on a layer value (a derived `clone`, a
  trait method implemented for the layer) reaches that layer: a layer holds
  nothing above itself;
- anything else on the wrapper or the kernel (a wrapper field, a clone, a
  closure argument, a generic callee) counts as Whole, so an unknown never
  reports a layer too low.

A function that reaches nothing reports Base, the lowest layer there is.

What `--narrowable` lists. A function or struct whose layer is below the type it declares,
and whose runtime parameters or fields are all plain shared references (`&T` or `&'a T`), so
a lower layer's `&` reference can take their place. A method on the runtime (`&self`), a
parameter taken by value or as `&mut`, and a struct field that owns the runtime or holds it
behind another pointer are never listed: they keep their declared type.

The second table lists the structs that hold the runtime the same way.

Limits. This is a name-based reading, not the compiler. It follows no call
through a generic bound or a trait object it cannot name, and it reads a
method of a layer struct as that layer. The compiler is the proof that a
function taking `&Base` reaches nothing higher: `Base` holds no higher layer
and dereferences to none. The script reports only and changes no source.

Scope: the non-test Rust sources the ratchet scans
(check-architecture-ratchet.py), with comments, literals and `#[cfg(test)]`
items blanked.
"""

import argparse
import bisect
import json
import re
import sys
from collections import defaultdict
from pathlib import Path

from rust_source import closing, is_test_name, mask_source, strip_test_items, top_delimiter

DEFAULT_ROOT = Path(__file__).resolve().parents[2]
CRATES = "crates"
RUNTIME_CRATE = "orbit_runtime"
LAYERS = ("Base", "Stored", "Host", "Run", "Whole")
LEVEL = {name: index for index, name in enumerate(LAYERS)}
WHOLE = LEVEL["Whole"]
# What a parameter of each runtime type can hold.
TYPE_LEVEL = {"Base": 0, "Stored": 1, "Host": 2, "Run": 3, "RuntimeKernel": 4, "OrbitRuntime": 4}
ACCESSORS = {"base": 0, "stored": 1, "host": 2, "run": 3}
# Method calls that hand back the same runtime.
SAME_RUNTIME = {"as_ref", "deref", "borrow"}
VIA_SHOWN = 3

IDENT = r"[A-Za-z_]\w*"
FN_NAME = re.compile(rf"\bfn\s+({IDENT})")
FN_TOKEN = re.compile(r"->|[<>(;{]")
IMPL = re.compile(r"\bimpl\b")
TRAIT = re.compile(rf"\btrait\s+({IDENT})")
STRUCT = re.compile(rf"\bstruct\s+({IDENT})")
TYPE_ALIAS = re.compile(rf"\btype\s+({IDENT})\s*(?:<[^=;]*>)?\s*=\s*([^;]+);")
USE = re.compile(r"\buse\s+([^;]+);")
RUNTIME_TYPE = re.compile(
    rf"(?:({IDENT})\s*::\s*)?\b(OrbitRuntime|RuntimeKernel|Base|Stored|Host|Run)\b(?!\s*(?:::|<))")
PLAIN_REF = re.compile(rf"^&\s*(?:'\w+\s+)?(?:{IDENT}\s*::\s*)*{IDENT}$")
PATH_BEFORE = re.compile(rf"((?:{IDENT}\s*::\s*)*{IDENT})\s*$")
SELF_PATTERN = r"(?<![\w.])self\b"
LET_BEFORE = re.compile(rf"\blet\s+(?:mut\s+)?({IDENT})\s*(?::[^=;]*)?=\s*$")


class Fn:
    """One function: where it is, what it declares and what it was found to reach."""

    def __init__(self, source, name, offset, params, body):
        self.source = source
        self.name = name
        self.offset = offset
        self.params = params      # (start, end) of the parameter list
        self.body = body          # (start, end) of the block, or None for a declaration
        self.container = None     # the innermost impl or trait block
        self.runtime = []         # [(access pattern, type name, plain shared reference)]
        self.has_self = False
        self.param_types = []     # the type text of each non-self parameter
        self.direct = 0
        self.uses = []            # [(level or None, description, edge or None)]
        self.reach = 0

    @property
    def declared(self):
        return max((TYPE_LEVEL[kind] for _, kind, _ in self.runtime), default=None)

    @property
    def declares(self):
        kinds = sorted({kind for _, kind, _ in self.runtime}, key=lambda kind: -TYPE_LEVEL[kind])
        return "+".join(kinds)

    @property
    def label(self):
        block = self.container
        if block is None:
            return self.name
        if block.kind == "trait":
            return f"{block.name}::{self.name}"
        if block.trait:
            return f"<{block.name} as {block.trait}>::{self.name}"
        return f"{block.name}::{self.name}"

    @property
    def location(self):
        return f"{self.source.path}:{self.source.line(self.offset)}"


class Block:
    """An `impl` or `trait` block."""

    def __init__(self, kind, name, trait, start, end):
        self.kind = kind
        self.name = name
        self.trait = trait
        self.start = start
        self.end = end


class Struct:
    """A struct with a field that holds the runtime."""

    def __init__(self, source, name, offset, fields):
        self.source = source
        self.name = name
        self.offset = offset
        self.fields = fields      # [(field name or index, type name, plain shared reference)]
        self.uses = []
        self.reach = 0

    @property
    def declared(self):
        return max(TYPE_LEVEL[kind] for _, kind, _ in self.fields)

    @property
    def declares(self):
        kinds = sorted({kind for _, kind, _ in self.fields}, key=lambda kind: -TYPE_LEVEL[kind])
        return "+".join(kinds)

    @property
    def label(self):
        return self.name

    @property
    def location(self):
        return f"{self.source.path}:{self.source.line(self.offset)}"


class Source:
    def __init__(self, path, masked):
        self.path = path
        self.masked = masked
        self._newlines = [match.start() for match in re.finditer("\n", masked)]
        parts = path.split("/")
        self.crate = parts[1].replace("-", "_")
        module = parts[3:]
        module[-1] = module[-1][:-3]
        if module[-1] in ("mod", "lib", "main"):
            module.pop()
        self.module = (self.crate, *module)
        self.uses = {}
        self.globs = []
        self.blocks = []
        self.fns = []
        self.structs = {}
        self.aliases = {}

    def line(self, offset):
        return bisect.bisect_right(self._newlines, offset) + 1

    def absolute(self, segments):
        """The crate-rooted path a path written in this file names."""
        first = segments[0]
        if first == "crate":
            return (self.crate, *segments[1:])
        if first == "self":
            return (*self.module, *segments[1:])
        if first == "super":
            count = 0
            while count < len(segments) and segments[count] == "super":
                count += 1
            return (*self.module[:len(self.module) - count], *segments[count:])
        if first in self.uses:
            return (*self.uses[first], *segments[1:])
        if first.startswith("orbit_") or first in ("std", "core", "alloc"):
            return tuple(segments)
        return (*self.module, *segments)


def value_pattern(name):
    """A pattern for a variable used as a value, not as a path segment."""
    return rf"(?<![\w.])(?<!::){name}\b(?!\s*::)"


def split_top(text, separator=","):
    """Split text at each separator outside brackets and angle brackets."""
    parts = []
    depth = 0
    start = 0
    index = 0
    while index < len(text):
        char = text[index]
        if char in "([{<":
            depth += 1
        elif char in ")]}":
            depth -= 1
        elif char == ">" and text[index - 1:index] != "-":
            depth -= 1
        elif char == separator and depth == 0:
            parts.append(text[start:index])
            start = index + 1
        index += 1
    parts.append(text[start:])
    return parts


def use_paths(tree, prefix=()):
    """Each `(segments, local name)` a use tree binds; a glob binds the name `*`."""
    tree = tree.strip()
    if not tree:
        return
    brace = tree.find("{")
    if brace != -1 and tree.endswith("}"):
        head = tuple(part.strip() for part in tree[:brace].split("::") if part.strip())
        for part in split_top(tree[brace + 1:-1]):
            yield from use_paths(part, prefix + head)
        return
    path, _, alias = tree.partition(" as ")
    segments = prefix + tuple(part.strip() for part in path.split("::") if part.strip())
    if not segments:
        return
    if segments[-1] == "self":
        segments = segments[:-1]
    yield segments, (alias.strip() or segments[-1])


def runtime_type(source, text):
    """`(type name, plain shared reference)` when the type text names the runtime."""
    for match in RUNTIME_TYPE.finditer(text):
        qualifier, name = match.groups()
        if name in ("OrbitRuntime", "RuntimeKernel"):
            return name, _plain(text)
        # `Host` and `Run` also name local types outside the runtime crate, so
        # a layer counts only where the name is the runtime's.
        local = source.structs_named(name) or name in source.traits
        target = source.uses.get(name, ())
        if source.crate == RUNTIME_CRATE and not local:
            return name, _plain(text)
        if qualifier == "runtime" or (not qualifier and "runtime" in target[:-1]) \
                or (not qualifier and target[:1] == (RUNTIME_CRATE,)):
            return name, _plain(text)
        # `use orbit_runtime::*` brings the layers in without naming them.
        if not qualifier and not target and not local \
                and any(glob[:1] == (RUNTIME_CRATE,) for glob in source.globs):
            return name, _plain(text)
    return None


def _plain(text):
    return PLAIN_REF.match(text.strip()) is not None


def scan_source(source):
    masked = source.masked
    for match in USE.finditer(masked):
        text = re.sub(r"\s+", " ", match.group(1))
        for segments, name in use_paths(text):
            if name == "*":
                source.globs.append(source.absolute(segments[:-1]) if len(segments) > 1 else ())
            elif segments[0] != name or len(segments) > 1:
                source.uses[name] = None, segments
    # Resolve after every name is known, so one `use` can build on another.
    pending = {name: segments for name, (_, segments) in source.uses.items()}
    source.uses = {}
    for name, segments in pending.items():
        source.uses[name] = source.absolute(segments) if segments[0] != name else tuple(segments)
    source.traits = {match.group(1) for match in TRAIT.finditer(masked)}
    source.struct_names = {match.group(1) for match in STRUCT.finditer(masked)}
    source.structs_named = lambda name: name in source.struct_names
    for match in TYPE_ALIAS.finditer(masked):
        target = PATH_BEFORE.search(re.sub(r"<[^;]*$", "", match.group(2)).strip())
        if target is not None:
            source.aliases[match.group(1)] = tuple(re.split(r"\s*::\s*", target.group(1)))
    scan_blocks(source)
    scan_structs(source)
    scan_fns(source)


def scan_blocks(source):
    masked = source.masked
    for match in IMPL.finditer(masked):
        before = masked[:match.start()].rstrip()
        if before and before[-1] not in "};]{" and not before.endswith("unsafe"):
            continue
        brace = top_delimiter(masked, match.end(), len(masked))
        if brace == -1 or masked[brace] != "{":
            continue
        header = masked[match.end():brace]
        header = re.split(r"\bwhere\b", header)[0].strip()
        if header.startswith("<"):
            depth = 0
            for index, char in enumerate(header):
                depth += char == "<"
                depth -= char == ">" and header[index - 1:index] != "-"
                if depth == 0:
                    header = header[index + 1:]
                    break
        trait, separator, target = header.rpartition(" for ")
        if not separator:
            trait = ""
        source.blocks.append(Block("impl", _type_name(target), _type_name(trait),
                                   brace, closing(masked, brace)))
    for match in TRAIT.finditer(masked):
        brace = top_delimiter(masked, match.end(), len(masked))
        if brace != -1 and masked[brace] == "{":
            source.blocks.append(Block("trait", match.group(1), match.group(1),
                                       brace, closing(masked, brace)))


def _type_name(text):
    text = re.sub(r"<.*", "", text.replace("\n", " ").strip().lstrip("&").replace("dyn ", ""))
    return text.split("::")[-1].strip()


def scan_structs(source):
    masked = source.masked
    for match in STRUCT.finditer(masked):
        index = match.end()
        if masked[index:index + 1] == "<":
            depth = 0
            while index < len(masked):
                depth += masked[index] == "<"
                depth -= masked[index] == ">"
                index += 1
                if depth == 0:
                    break
        rest = re.match(r"\s*(?:where[^{(;]*)?([{(])", masked[index:])
        if rest is None:
            continue
        open_index = index + rest.end() - 1
        body = masked[open_index + 1:closing(masked, open_index)]
        fields = []
        for position, field in enumerate(split_top(body)):
            field = re.sub(r"#\s*\[[^\]]*\]", " ", field)
            field = re.sub(r"^\s*pub(?:\s*\([^)]*\))?\s+", "", field.strip())
            if masked[open_index] == "{":
                name, separator, kind = field.partition(":")
                if not separator:
                    continue
                name = name.strip()
            else:
                name, kind = str(position), field
            found = runtime_type(source, kind)
            if found is not None:
                fields.append((name, found[0], found[1]))
        if fields:
            source.structs[match.group(1)] = Struct(source, match.group(1), match.start(), fields)


def scan_fns(source):
    masked = source.masked
    for name in FN_NAME.finditer(masked):
        index = name.end()
        depth = 0
        params = None
        while True:
            token = FN_TOKEN.search(masked, index)
            if token is None:
                break
            text = token.group()
            if text == "<":
                depth += 1
            elif text == ">":
                depth = max(depth - 1, 0)
            elif depth == 0 and text == "(":
                params = (token.start(), closing(masked, token.start()))
                break
            elif depth == 0 and text in (";", "{"):
                break
            index = token.end()
        if params is None:
            continue
        delimiter = top_delimiter(masked, params[1] + 1, len(masked))
        body = None
        if delimiter != -1 and masked[delimiter] == "{":
            body = (delimiter, closing(masked, delimiter))
        source.fns.append(Fn(source, name.group(1), name.start(), params, body))
    blocks = sorted(source.blocks, key=lambda block: block.end - block.start)
    for function in source.fns:
        function.container = next(
            (block for block in blocks if block.start < function.offset < block.end), None)


def read_params(graph, function):
    """Find the runtime parameters of a function and the structs it is handed."""
    source = function.source
    text = source.masked[function.params[0] + 1:function.params[1]]
    block = function.container
    held = []
    for param in split_top(text):
        param = re.sub(r"#\s*\[[^\]]*\]", " ", param).strip()
        if not param:
            continue
        if re.match(r"(?:&\s*(?:'\w+\s+)?)?(?:mut\s+)?self\b", param):
            function.has_self = True
            if block is None or block.kind != "impl":
                continue
            if block.name in ("OrbitRuntime", "RuntimeKernel"):
                function.runtime.append((SELF_PATTERN, block.name, False))
            else:
                struct = graph.held_struct(source, block.name)
                if struct is not None:
                    held.append(("self", struct))
            continue
        pattern, separator, kind = param.partition(":")
        if not separator:
            continue
        function.param_types.append(kind.strip())
        name = re.sub(r"^\s*mut\s+", "", pattern.strip())
        if not re.fullmatch(IDENT, name):
            continue
        found = runtime_type(source, kind)
        if found is not None:
            function.runtime.append((value_pattern(name), found[0], found[1]))
            continue
        for word in set(re.findall(IDENT, kind)):
            struct = graph.held_struct(source, word)
            if struct is not None:
                held.append((name, struct))
    return held


def nearest(structs, source):
    """The struct of that name closest to a file, by shared module path."""
    best = None
    best_score = 0
    for struct in structs:
        if struct.source.crate != source.crate:
            continue
        score = 1
        for ours, theirs in zip(source.module, struct.source.module):
            if ours != theirs:
                break
            score += 1
        if struct.source is source:
            score += 100
        if score > best_score:
            best, best_score = struct, score
    return best


class Graph:
    def __init__(self, sources):
        self.sources = sources
        self.modules = {source.module: source for source in sources}
        self.carriers = defaultdict(list)
        for source in sources:
            for struct in source.structs.values():
                self.carriers[struct.name].append(struct)
        self.fns = []
        self.by_name = defaultdict(list)
        self.kernel_methods = defaultdict(list)
        self.layer_methods = defaultdict(set)
        self.groups = defaultdict(list)
        held_by = []
        for source in sources:
            for function in source.fns:
                held = read_params(self, function)
                block = function.container
                if block is not None and block.kind == "impl" and function.has_self \
                        and block.name in ACCESSORS_OF and source.crate == RUNTIME_CRATE:
                    self.layer_methods[block.name].add(function.name)
                if function.runtime:
                    self.fns.append(function)
                    self.by_name[function.name].append(function)
                    if function.runtime[0][0] == SELF_PATTERN:
                        self.kernel_methods[function.name].append(function)
                    elif block is not None and (block.kind == "trait" or block.trait):
                        self.groups[(block.trait, function.name)].append(function)
                if held and function.body is not None:
                    held_by.append((function, held))
        for function in self.fns:
            if function.body is not None:
                for pattern, kind, _ in function.runtime:
                    self.read_uses(function, function, pattern, kind)
        for function, held in held_by:
            text = self.body_text(function)
            for name, struct in held:
                for field, kind, _ in struct.fields:
                    pattern = rf"(?<![\w.]){name}\s*\.\s*{field}\b(?!\s*(?:::|\())"
                    self.read_uses(struct, function, pattern, kind)
                    # `let Self { rt, .. } = *self;` binds the held runtime to a local.
                    for fields in re.findall(
                            rf"\b(?:Self|{struct.name})\s*\{{([^{{}}]*)\}}\s*=\s*[&*]*\s*{name}\b",
                            text):
                        bound = re.search(rf"(?<![\w:]){field}\b(?:\s*:\s*({IDENT}))?", fields)
                        if bound is not None:
                            local = value_pattern(bound.group(1) or field)
                            self.read_uses(struct, function, local, kind, declared=True)

    def body_text(self, function):
        """The body with nested function items blanked."""
        masked = function.source.masked
        start, end = function.body
        text = masked[start:end + 1]
        for other in function.source.fns:
            if other is not function and other.body is not None \
                    and start < other.offset and other.body[1] < end:
                text = (text[:other.offset - start]
                        + " " * (other.body[1] + 1 - other.offset)
                        + text[other.body[1] + 1 - start:])
        return text

    def read_uses(self, owner, function, pattern, kind, declared=False):
        text = self.body_text(function)
        patterns = [pattern]
        seen = set()
        if declared:
            # The first match is the binding itself, inside a pattern.
            first = re.search(pattern, text)
            if first is not None:
                seen.add(first.start())
        while patterns:
            current = patterns.pop()
            for match in re.finditer(current, text):
                if match.start() in seen:
                    continue
                seen.add(match.start())
                for use in self.classify(function, text, match.start(), match.end(), kind):
                    if use[0] == "alias":
                        patterns.append(value_pattern(use[1]))
                    else:
                        owner.uses.append(use)

    def classify(self, function, text, start, end, kind):
        """Yield `(level, description, callee nodes)` for one use of the runtime."""
        level = TYPE_LEVEL[kind]
        index = _skip_space(text, end)
        while text[index:index + 1] == ".":
            name_match = re.compile(rf"\s*({IDENT}|\d+)").match(text, index + 1)
            if name_match is None:
                break
            name = name_match.group(1)
            after = _skip_space(text, name_match.end())
            called = text[after:after + 1] == "(" or text[after:after + 3] == "::<"
            if not called:
                if name == "kernel" and kind == "OrbitRuntime":
                    kind, index = "RuntimeKernel", after
                    continue
                if name == "run" and kind == "RuntimeKernel":
                    kind, level, index = "Run", TYPE_LEVEL["Run"], after
                    continue
                if name == "await":
                    break
                if level < WHOLE:
                    yield level, f".{name}", None
                else:
                    yield WHOLE, f"field .{name}", None
                return
            if name in SAME_RUNTIME:
                index = _skip_space(text, closing(text, text.index("(", after)) + 1)
                continue
            accessor = ACCESSORS.get(name.removesuffix("_mut"))
            if accessor is not None and accessor <= level:
                yield accessor, f".{name}()", None
                return
            if level < WHOLE:
                # A layer holds nothing above itself, so a method this script cannot
                # name (a derived `clone`, a trait method) still reaches that layer.
                if name in self.layer_methods[kind]:
                    yield level, f".{name}()", None
                else:
                    yield level, f".{name}() on {kind}", None
                return
            if name in ("clone", "to_owned"):
                yield WHOLE, f".{name}() takes the whole runtime", None
                return
            callees = [callee for callee in self.kernel_methods.get(name, ())
                       if kind == "OrbitRuntime" or callee.runtime[0][1] == "RuntimeKernel"]
            if callees:
                yield None, f".{name}()", callees
            else:
                yield WHOLE, f".{name}() is not a kernel method", None
            return
        # A value use: an argument, a struct field, an alias or something unknown.
        before = start
        while True:
            stripped = text[:before].rstrip()
            if stripped.endswith(("&", "*")):
                before = len(stripped) - 1
            elif re.search(r"&\s*mut$", stripped):
                before = stripped.rindex("&")
            else:
                before = len(stripped)
                break
        previous = text[before - 1:before]
        following = text[index:index + 1]
        if previous == "|" or following == "|":
            return  # a closure parameter of the same name
        if re.search(r"\blet(?:\s+mut)?$", text[:before]) or following == ":" \
                and text[index:index + 2] != "::" and previous in "{,(":
            if previous in "{," and following == ":":
                return  # a field label
            if previous != "(":
                return  # a new binding of the same name
        if previous in "(," and following in ",)":
            yield from self.argument(function, text, before, kind)
            return
        if (previous in "{," and following in ",}") or (previous == ":" and following in ",}"):
            open_index = _opener(text, before)
            if open_index is not None and text[open_index] == "{":
                path = PATH_BEFORE.search(text[:open_index])
                if path is not None and path.group(1).split("::")[-1].strip()[:1].isupper():
                    yield from self.construct(function, path.group(1), None, kind)
                    return
        if previous == "=" and following == ";":
            let = LET_BEFORE.search(text[:before])
            if let is not None:
                yield "alias", let.group(1), None
                return
        snippet = re.sub(r"\s+", " ", text[max(before - 24, 0):index + 12]).strip()
        yield min(level, WHOLE), f"unfollowed use `{snippet}`", None

    def argument(self, function, text, position, kind):
        level = TYPE_LEVEL[kind]
        open_index = _opener(text, position)
        if open_index is None or text[open_index] != "(":
            yield level, "unfollowed argument", None
            return
        head = text[:open_index].rstrip()
        if head.endswith(">"):
            turbofish = _open_angle(head)
            if turbofish is not None:
                head = head[:turbofish].rstrip().removesuffix("::").rstrip()
        path = PATH_BEFORE.search(head)
        if path is None or head.endswith("!"):
            yield level, "unfollowed argument of an expression or macro", None
            return
        segments = tuple(re.split(r"\s*::\s*", path.group(1)))
        name = segments[-1]
        if text[:path.start()].rstrip().endswith("."):
            callees = [callee for callee in self.by_name.get(name, ())
                       if callee.has_self and _accepts(callee, kind)]
            if callees:
                yield None, f".{name}(rt)", callees
            else:
                yield level, f"unfollowed method .{name}(rt)", None
            return
        if name[:1].isupper():
            position_index = len(split_top(text[open_index + 1:position])) - 1
            yield from self.construct(function, path.group(1), position_index, kind)
            return
        if len(segments) > 1 and segments[-2] in ("RuntimeKernel", "OrbitRuntime"):
            callees = list(self.kernel_methods.get(name, ()))
        else:
            candidates = [callee for callee in self.by_name.get(name, ())
                          if _accepts(callee, kind)]
            callees = self.resolve(function, segments, candidates)
        if callees:
            yield None, f"{name}(rt)", callees
        else:
            yield level, f"unfollowed call {'::'.join(segments)}(rt)", None

    def construct(self, function, path, position, kind):
        """A struct built around the runtime: `Port(rt)` or `Ctx { rt }`."""
        level = TYPE_LEVEL[kind]
        segments = tuple(re.split(r"\s*::\s*", path.strip()))
        name = segments[-1]
        block = function.container
        if name == "Self" and block is not None:
            segments = (block.name,)
        struct = self.resolve_struct(function.source, segments)
        if struct is None:
            yield level, f"unfollowed constructor {path}(rt)", None
            return
        if position is not None and str(position) not in {field for field, _, _ in struct.fields}:
            yield level, f"unfollowed constructor {path}(rt)", None
            return
        yield None, f"{struct.name} holds it", [struct]

    def held_struct(self, source, name):
        """The runtime-holding struct a type name in a file means, or None."""
        if name not in self.carriers and name not in source.uses and name not in source.aliases:
            return None
        return self.resolve_struct(source, (name,))

    def resolve_struct(self, source, segments, depth=0):
        name = segments[-1]
        if depth > 6:
            return None
        target = source.absolute(segments) if len(segments) > 1 or name in source.uses else None
        if target is None:
            if name in source.structs:
                return source.structs[name]
            if name in source.struct_names or name in source.traits:
                return None
            if name in source.aliases:
                return self.resolve_struct(source, source.aliases[name], depth + 1)
            return nearest(self.carriers.get(name, ()), source)
        module = self.modules.get(target[:-1])
        if module is not None:
            if target[-1] in module.structs:
                return module.structs[target[-1]]
            if target[-1] in module.aliases:
                return self.resolve_struct(module, module.aliases[target[-1]], depth + 1)
            if target[-1] in module.uses:
                return self.resolve_struct(module, (target[-1],), depth + 1)
        matches = [struct for struct in self.carriers.get(target[-1], ())
                   if struct.source.module[:len(target) - 1] == target[:-1]]
        if len(matches) == 1:
            return matches[0]
        return None

    def resolve(self, function, segments, candidates):
        """The functions a call path can name among the same-named candidates."""
        if len(candidates) <= 1:
            return candidates
        source = function.source
        name = segments[-1]
        block = function.container
        if len(segments) > 1 and segments[-2][:1].isupper():
            kind = segments[-2]
            if kind == "Self" and block is not None:
                kind = block.name
            typed = [callee for callee in candidates
                     if callee.container is not None and callee.container.name == kind]
            return typed or candidates
        free = [callee for callee in candidates
                if callee.container is None or not callee.has_self]
        if len(segments) == 1 and name not in source.uses:
            local = [callee for callee in free if callee.source is source]
            if local:
                return local
            for glob in source.globs:
                found = self.under(free, glob)
                if found:
                    return found
            return candidates
        found = self.follow(source.absolute(segments), free, 0)
        return found or candidates

    def follow(self, target, candidates, depth):
        found = self.under(candidates, target[:-1])
        if found or depth > 6:
            return found
        module = self.modules.get(target[:-1])
        if module is None:
            return []
        if target[-1] in module.uses and module.uses[target[-1]] != target:
            return self.follow(module.uses[target[-1]], candidates, depth + 1)
        for glob in module.globs:
            found = self.under(candidates, glob)
            if found:
                return found
        return []

    @staticmethod
    def under(candidates, module):
        """Candidates defined in a module or re-exported from below it; the nearest win."""
        found = [callee for callee in candidates
                 if callee.source.module[:len(module)] == tuple(module)]
        if not found:
            return []
        depth = min(len(callee.source.module) for callee in found)
        exact = [callee for callee in found if callee.source.module == tuple(module)]
        return exact or [callee for callee in found if len(callee.source.module) == depth]

    def solve(self):
        nodes = list(self.fns) + [struct for structs in self.carriers.values()
                                  for struct in structs]
        edges = defaultdict(set)
        for node in nodes:
            node.reach = max((level for level, _, _ in node.uses if level is not None), default=0)
            for _, _, callees in node.uses:
                for callee in callees or ():
                    edges[node].add(callee)
        for members in self.groups.values():
            for member in members:
                edges[member].update(other for other in members if other is not member)
        changed = True
        while changed:
            changed = False
            for node, callees in edges.items():
                reach = max((callee.reach for callee in callees), default=0)
                if reach > node.reach:
                    node.reach = reach
                    changed = True
        return nodes


ACCESSORS_OF = ("Base", "Stored", "Host", "Run")


def _accepts(callee, kind):
    """Whether a callee has a parameter the argument's type can be passed to."""
    if kind == "OrbitRuntime":
        accepted = ("OrbitRuntime", "RuntimeKernel")
    else:
        accepted = (kind,)
    return any(not pattern == SELF_PATTERN and declared in accepted
               for pattern, declared, _ in callee.runtime)


def _skip_space(text, index):
    while index < len(text) and text[index] in " \t\r\n":
        index += 1
    return index


def _opener(text, position):
    """Offset of the bracket that encloses a position, or None."""
    depth = 0
    for index in range(position - 1, -1, -1):
        char = text[index]
        if char in ")]}":
            depth += 1
        elif char in "([{":
            if depth == 0:
                return index
            depth -= 1
    return None


def _open_angle(text):
    """Offset of the `<` matching a trailing `>`, or None."""
    depth = 0
    for index in range(len(text) - 1, -1, -1):
        char = text[index]
        if char == ">" and text[index - 1:index] != "-":
            depth += 1
        elif char == "<":
            depth -= 1
            if depth == 0:
                return index
    return None


def via(node):
    """The uses that put a node at its layer."""
    reasons = []
    for level, description, callees in node.uses:
        if level is None:
            top = max(callees, key=lambda callee: callee.reach)
            if top.reach != node.reach:
                continue
            description = f"{description} -> {top.label} ({top.location})"
        elif level != node.reach:
            continue
        if description not in reasons:
            reasons.append(description)
    if not reasons and isinstance(node, Fn):
        block = node.container
        if block is not None and (block.kind == "trait" or block.trait):
            reasons.append(f"another implementation of {block.trait}::{node.name}")
    more = len(reasons) - VIA_SHOWN
    shown = "; ".join(reasons[:VIA_SHOWN])
    return shown + (f"; and {more} more" if more > 0 else "")


def rust_sources(root):
    if not (root / CRATES).is_dir():
        raise ValueError(f"{root}: expected crates/ directory")
    sources = []
    for path in sorted((root / CRATES).glob("*/src/**/*.rs")):
        relative = path.relative_to(root).as_posix()
        if any(is_test_name(part) for part in relative.split("/")):
            continue
        masked = strip_test_items(mask_source(path.read_text(encoding="utf-8")))
        sources.append(Source(relative, masked))
    return sources


def measure(root):
    """Return `(functions, structs)`, each with its declared type and reached layer."""
    sources = rust_sources(root)
    for source in sources:
        scan_source(source)
    graph = Graph(sources)
    nodes = graph.solve()
    functions = sorted((node for node in nodes if isinstance(node, Fn)),
                       key=lambda node: (node.source.path, node.offset))
    structs = sorted((node for node in nodes if isinstance(node, Struct)),
                     key=lambda node: (node.source.path, node.offset))
    return functions, structs


def record(node):
    entry = {
        "path": node.source.path,
        "line": node.source.line(node.offset),
        "name": node.label,
        "declares": node.declares,
        "reaches": LAYERS[node.reach],
        "via": via(node) if node.reach else "",
    }
    if isinstance(node, Fn):
        entry["narrowable"] = narrowable(node)
    else:
        entry["narrowable"] = node.reach < node.declared and all(
            plain for _, _, plain in node.fields)
    return entry


def narrowable(function):
    """Whether a function declares a higher type than it reaches.

    Every runtime parameter must be a plain `&` reference, which excludes `&self`.
    """
    return function.reach < function.declared and all(
        plain and not pattern == SELF_PATTERN for pattern, _, plain in function.runtime)


def summary(functions, structs):
    lines = []
    for title, nodes in (("functions that take the runtime", functions),
                         ("structs that hold the runtime", structs)):
        table = defaultdict(lambda: defaultdict(int))
        for node in nodes:
            table[node.declares][LAYERS[node.reach]] += 1
        lines.append(f"{title}: {len(nodes)}")
        lines.append(f"  {'declares':<28}" + "".join(f"{layer:>8}" for layer in LAYERS))
        for declares in sorted(table, key=lambda kind: (
                max(TYPE_LEVEL[part] for part in kind.split("+")), kind)):
            lines.append(f"  {declares:<28}"
                         + "".join(f"{table[declares][layer]:>8}" for layer in LAYERS))
    above = [node for node in functions + structs if node.reach > node.declared]
    lines.append(f"declared below what they reach: {len(above)}")
    lines.extend(f"  {node.location} {node.label} declares={node.declares} "
                 f"reaches={LAYERS[node.reach]} via {via(node)}" for node in above)
    return lines


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=DEFAULT_ROOT,
                        help="repository root (default: this checkout)")
    parser.add_argument("--summary", action="store_true", help="print the summary only")
    parser.add_argument("--reaches", choices=LAYERS,
                        help="list only the functions and structs that reach this layer")
    parser.add_argument("--narrowable", action="store_true",
                        help="list only the functions and structs declared above what they reach, "
                             "with a plain & runtime parameter or field")
    parser.add_argument("--json", action="store_true", help="print JSON instead of text")
    args = parser.parse_args(argv)
    try:
        functions, structs = measure(args.root.resolve())
    except (OSError, ValueError) as error:
        print(f"runtime layers: cannot scan: {error}", file=sys.stderr)
        return 2

    def selected(nodes):
        return [node for node in nodes
                if (args.reaches is None or LAYERS[node.reach] == args.reaches)
                and (not args.narrowable or record(node)["narrowable"])]

    if args.json:
        print(json.dumps({"functions": [record(node) for node in selected(functions)],
                          "structs": [record(node) for node in selected(structs)]}, indent=1))
        return 0
    if not args.summary:
        for title, nodes in (("functions", selected(functions)), ("structs", selected(structs))):
            print(f"# {title}")
            for node in nodes:
                reason = via(node) if node.reach else ""
                print(f"{node.location} {node.label} declares={node.declares} "
                      f"reaches={LAYERS[node.reach]}" + (f" via {reason}" if reason else ""))
        print()
    print("\n".join(summary(functions, structs)))
    return 0


if __name__ == "__main__":
    sys.exit(main())

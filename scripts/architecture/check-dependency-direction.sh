#!/usr/bin/env bash
set -euo pipefail

if ! command -v rg >/dev/null 2>&1; then
  echo "check-dependency-direction: ripgrep (rg) is required; install it before running" >&2
  exit 1
fi

repo_root="$(cd "$(dirname "$0")/../.." && pwd)"

fail=0

# Conditional scans intentionally accept rg's no-match status (1), but an IO
# error is itself a violation. Emit a match on stdout too, so command
# substitutions and exclusion pipelines cannot turn a scan error into clean.
dependency_matches() {
  local status=0
  command rg "$@" || status=$?
  if [[ "$status" -gt 1 ]]; then
    printf 'dependency scan failed (ripgrep exit %s)\n' "$status"
    return 0
  fi
  return "$status"
}

allowed_internal_deps() {
  case "$1" in
    orbit-types)
      echo ""
      ;;
    orbit-common)
      echo "orbit-types"
      ;;
    orbit-config)
      # Config owns config.toml admission, layering, and persistence; it is a
      # leaf above the shared mechanism crates and depends on nothing higher.
      echo "orbit-common orbit-types"
      ;;
    orbit-clock)
      # The host's sweep clock (clock.toml, unit rendering, install, health).
      # It names only the shared mechanisms so it compiles beside the
      # orbit-store chain, not inside the serial orbit-core library [ORB-22688].
      echo "orbit-common"
      ;;
    orbit-registry)
      # Registry owns local machine/workspace files. Since ORB-12725 this
      # machine's identity is the `[machine]` table in the global config.toml,
      # so Registry reads it through orbit-config's admission rather than
      # keeping a second parser and a second set of validators.
      echo "orbit-common orbit-config orbit-types"
      ;;
    orbit-policy)
      echo "orbit-common orbit-types"
      ;;
    orbit-exec)
      # Its dev-only self dependency enables the `test-support` feature.
      echo "orbit-common orbit-exec orbit-types"
      ;;
    orbit-store)
      # Its dev-only self dependency enables the `test-support` feature.
      echo "orbit-common orbit-store orbit-types"
      ;;
    orbit-search)
      echo "orbit-common orbit-types"
      ;;
    orbit-tools)
      # Its dev-only self dependency enables the `test-support` feature.
      echo "orbit-common orbit-exec orbit-policy orbit-tools orbit-types"
      ;;
    orbit-agent)
      echo "orbit-common orbit-types"
      ;;
    orbit-engine)
      # Its dev-only self dependency enables the `test-support` feature.
      echo "orbit-agent orbit-common orbit-engine orbit-exec orbit-store orbit-tools orbit-types"
      ;;
    orbit-automation)
      echo "orbit-common orbit-store orbit-types"
      ;;
    orbit-runtime)
      # The runtime kernel sits below Core's use cases. It reaches them only
      # through the port Core supplies, so it never depends on orbit-core.
      echo "orbit-common orbit-config orbit-engine orbit-exec orbit-policy orbit-search orbit-store orbit-tools orbit-types"
      ;;
    orbit-core)
      # Core's script steps, CodeQL fulfilment, plugin conformance, browser kit
      # reads and host probes use Exec in production; sandbox regression tests
      # also compose Core with Exec's `test-support` feature.
      # Its dev-only self dependency enables the `test-support` feature.
      echo "orbit-automation orbit-clock orbit-common orbit-config orbit-core orbit-search orbit-engine orbit-exec orbit-policy orbit-registry orbit-runtime orbit-store orbit-tools orbit-types"
      ;;
    orbit-cmd)
      # The shared application composition layer joins Core runtime kernels to
      # machine-local Registry state for CLI and dashboard consumers. It
      # implements the kernel's workspace-catalog trait, so it names the kernel.
      echo "orbit-common orbit-config orbit-core orbit-mcp orbit-registry orbit-runtime orbit-store orbit-tools orbit-types"
      ;;
    orbit-mcp)
      # MCP owns framing, canonical discovery, and direct SSH stdio transport.
      # Its dev-only self dependency enables scoped transport fixture caps.
      echo "orbit-common orbit-mcp orbit-registry orbit-tools orbit-types"
      ;;
    orbit-web)
      # Startup machine settings are host-local inputs.
      # It reaches a workspace only through orbit-core's apps, so it has no
      # edge to orbit-runtime, orbit-store or orbit-engine.
      # Its dev-only self dependency enables the `test-support` feature.
      echo "orbit-common orbit-cmd orbit-config orbit-core orbit-registry orbit-types orbit-web"
      ;;
    orbit-cli)
      # The executable assembles MCP and Web feature crates with Registry state
      # and Core's apps; it has no edge to orbit-runtime, orbit-store or
      # orbit-engine.
      echo "orbit-common orbit-cmd orbit-config orbit-core orbit-mcp orbit-registry orbit-web orbit-types orbit-exec orbit-tools"
      ;;
    *)
      return 1
      ;;
  esac
}

allowed_dev_only_deps() {
  case "$1" in
    orbit-tools)
      # Tools' own integration tests enable its `test-support` feature.
      echo "orbit-tools"
      ;;
    orbit-store)
      # Store's own integration tests enable its `test-support` feature.
      echo "orbit-store"
      ;;
    orbit-mcp)
      # Only integration tests enable its test-support transport hooks.
      echo "orbit-mcp"
      ;;
    orbit-web)
      # Only integration tests enable its test-support fixture hooks.
      echo "orbit-web"
      ;;
    orbit-cli)
      echo "orbit-exec orbit-tools"
      ;;
    orbit-engine)
      # Engine's own tests enable its `test-support` feature to build host
      # doubles from individual capability fixtures; no other crate is reached.
      echo "orbit-engine"
      ;;
    orbit-core)
      # Core's own integration tests enable its `test-support` feature to
      # substitute the detached pipeline worker, and its integration tests
      # reach orbit-policy directly; production code reaches policy through
      # orbit-runtime (and orbit-tools), never directly.
      echo "orbit-core orbit-policy"
      ;;
    orbit-exec)
      # Exec's own integration tests enable its `test-support` feature.
      echo "orbit-exec"
      ;;
    *)
      echo ""
      ;;
  esac
}

contains_word() {
  local haystack="$1"
  local needle="$2"
  for word in $haystack; do
    if [[ "$word" == "$needle" ]]; then
      return 0
    fi
  done
  return 1
}

load_workspace_crates() {
  cargo metadata --format-version 1 --no-deps --manifest-path "$repo_root/Cargo.toml" |
    python3 -c '
import json
import sys

metadata = json.load(sys.stdin)
workspace_members = set(metadata["workspace_members"])
workspace_crates = sorted(
    (package["name"], package["manifest_path"])
    for package in metadata["packages"]
    if package["id"] in workspace_members
    and package["name"].startswith("orbit-")
)
for crate, manifest_path in workspace_crates:
    print(f"{crate}\t{manifest_path}")
'
}

load_workspace_dependencies() {
  cargo metadata --format-version 1 --no-deps --manifest-path "$repo_root/Cargo.toml" |
    python3 -c '
import json
import sys

metadata = json.load(sys.stdin)
workspace_members = set(metadata["workspace_members"])
workspace_crates = {
    package["name"]: package
    for package in metadata["packages"]
    if package["id"] in workspace_members
    and package["name"].startswith("orbit-")
}
for crate in sorted(workspace_crates):
    manifest = workspace_crates[crate]["manifest_path"]
    for dependency in workspace_crates[crate]["dependencies"]:
        dependency_name = dependency["name"]
        if dependency_name.startswith("orbit-"):
            kind = dependency["kind"] or "normal"
            print(f"{crate}\t{manifest}\t{dependency_name}\t{kind}")
'
}

workspace_crates=()
workspace_manifests=()
while IFS=$'\t' read -r crate manifest; do
  if [[ -n "$crate" ]]; then
    workspace_crates+=("$crate")
    workspace_manifests+=("$manifest")
  fi
done < <(load_workspace_crates)

if [[ "${#workspace_crates[@]}" -eq 0 ]]; then
  echo "no orbit workspace crates discovered from cargo metadata"
  exit 1
fi

for index in "${!workspace_crates[@]}"; do
  crate="${workspace_crates[$index]}"
  manifest="${workspace_manifests[$index]}"
  if [[ ! -f "$manifest" ]]; then
    echo "missing manifest for ${crate}: ${manifest}"
    fail=1
    continue
  fi

  if ! allowed_internal_deps "$crate" >/dev/null; then
    echo "missing dependency direction policy for workspace crate '${crate}'"
    fail=1
  fi
done

# Cargo metadata resolves workspace inheritance, so inspect the manifests to
# catch a member that pins a dependency already defined by the workspace.
# Include target-specific and dev/build dependencies, not just production ones.
if ! python3 - "$repo_root/Cargo.toml" "${workspace_manifests[@]}" <<'PY'
import pathlib
import sys
import tomllib

workspace_manifest = pathlib.Path(sys.argv[1])
workspace_deps = tomllib.loads(workspace_manifest.read_text())["workspace"]["dependencies"]
failed = False


def check_group(manifest, section, dependencies):
    global failed
    for name, declaration in dependencies.items():
        package = declaration.get("package", name) if isinstance(declaration, dict) else name
        if (name in workspace_deps or package in workspace_deps) and not (
            isinstance(declaration, dict) and declaration.get("workspace") is True
        ):
            print(
                f"{manifest}: {section}.{name} must inherit its workspace dependency "
                "with workspace = true"
            )
            failed = True


def is_rusqlite(name, declaration):
    package = declaration.get("package", name) if isinstance(declaration, dict) else name
    if isinstance(declaration, dict) and declaration.get("workspace") is True:
        inherited = workspace_deps.get(name)
        if isinstance(inherited, dict):
            package = inherited.get("package", package)
    return package == "rusqlite"


for raw_path in sys.argv[2:]:
    path = pathlib.Path(raw_path)
    manifest = path.relative_to(workspace_manifest.parent)
    data = tomllib.loads(path.read_text())
    crate_name = data.get("package", {}).get("name", "")
    for section in ("dependencies", "dev-dependencies", "build-dependencies"):
        check_group(manifest, section, data.get(section, {}))
    for target, groups in data.get("target", {}).items():
        for section in ("dependencies", "dev-dependencies", "build-dependencies"):
            check_group(manifest, f"target.{target}.{section}", groups.get(section, {}))
    # Only the three SQLite-owning crates may depend on `rusqlite` in production
    # (`[dependencies]` / `[build-dependencies]`).
    if crate_name not in ("orbit-store", "orbit-search", "orbit-common"):
        for section in ("dependencies", "build-dependencies"):
            if any(is_rusqlite(name, value) for name, value in data.get(section, {}).items()):
                print(
                    f"{manifest}: {section}.rusqlite is forbidden outside "
                    "orbit-store, orbit-search and orbit-common"
                )
                failed = True
        for target, groups in data.get("target", {}).items():
            for section in ("dependencies", "build-dependencies"):
                if any(is_rusqlite(name, value) for name, value in groups.get(section, {}).items()):
                    print(
                        f"{manifest}: target.{target}.{section}.rusqlite is forbidden outside "
                        "orbit-store, orbit-search and orbit-common"
                    )
                    failed = True

sys.exit(1 if failed else 0)
PY
then
  fail=1
fi

# Process substitution hides a failed listing from set -e and pipefail, so a
# failed cargo metadata run would look like a crate with no internal dependencies.
dependency_listing="$(mktemp)"
worker_dir="$(mktemp -d)"
req_fifo="$worker_dir/req.fifo"
resp_fifo="$worker_dir/resp.fifo"
worker_out="$worker_dir/out"
worker_err="$worker_dir/err"
worker_pid=""

cleanup_guard_scratch() {
  rm -f "$dependency_listing"
  if [[ -n "$worker_pid" ]]; then
    exec 7>&- 2>/dev/null || true
    exec 5>&- 6>&- 2>/dev/null || true
    wait "$worker_pid" 2>/dev/null || true
    exec 8<&- 2>/dev/null || true
    worker_pid=""
  fi
  rm -rf "$worker_dir"
}
trap cleanup_guard_scratch EXIT
if ! load_workspace_dependencies >"$dependency_listing"; then
  echo "workspace dependency listing failed"
  exit 1
fi

while IFS=$'\t' read -r crate manifest dependency kind; do
  allowed="$(allowed_internal_deps "$crate")"

  if contains_word "$(allowed_dev_only_deps "$crate")" "$dependency" && [[ "$kind" != "dev" ]]; then
    echo "dependency '${dependency}' in ${manifest} must remain dev-only (kind: ${kind})"
    fail=1
  fi

  if [[ -n "$dependency" ]] && ! contains_word "$allowed" "$dependency"; then
    echo "forbidden dependency '${dependency}' found in ${manifest}"
    echo "  allowed internal deps for ${crate}: ${allowed:-<none>}"
    fail=1
  fi
done < "$dependency_listing"

mkfifo "$req_fifo" "$resp_fifo"
exec 5<>"$req_fifo" 6<>"$resp_fifo"
(
  exec 5>&-
  rc=0
  python3 -u - "$req_fifo" "$resp_fifo" "$worker_out" "$worker_err" "$repo_root" <<'PY' || rc=$?
import io
import pathlib
import re
import sys

req_fifo, resp_fifo, out_path, err_path, repo_root_arg = sys.argv[1:6]
repo_root_path = pathlib.Path(repo_root_arg)
repo_root_resolved = repo_root_path.resolve()

token_split_re = re.compile(
    r"(?P<line>//[^\n]*)|(?P<block>/\*)"
    r'|(?P<raw>(?:br|cr|r)(?P<hashes>\#*)")'
    r'|(?P<literal>(?:b|c)?"(?:\\[\s\S]|[^"\\])*"'
    r"|b?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|[^\n])|[^'\\\n])')"
    r"|::|[^\W\d]\w*|\S"
)
token_raw_re = re.compile(
    r"(?P<line>//[^\n]*)|(?P<block>/\*)"
    r'|(?P<raw>(?:br|cr|r)(?P<hashes>\#*)")'
    r'|(?P<literal>(?:b|c)?"(?:\\[\s\S]|[^"\\])*"'
    r"|b?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|[^\n])|[^'\\\n])')"
    r"|::|r\#[^\W\d]\w*|[^\W\d]\w*|\S"
)
block_delimiter = re.compile(r"/\*|\*/")
identifier = re.compile(r"[^\W\d]\w*")

rs_files_cache = {}
file_cache = {}
orbit_runtime_methods_cache = {}


def sorted_rs_files(target):
    cached = rs_files_cache.get(target)
    if cached is None:
        cached = sorted(target.rglob("*.rs"))
        rs_files_cache[target] = cached
    return cached


def production_files(root, base):
    paths = [root] if root.is_file() else sorted_rs_files(root)
    result = []
    for path in paths:
        rel = path.relative_to(base)
        if "tests" in rel.parts[:-1] or rel.name == "tests.rs":
            continue
        result.append((path, rel))
    return result


def code_tokens(source, token_re):
    """Skip Rust comments and literals without losing diagnostic offsets."""
    index = 0
    while match := token_re.search(source, index):
        index = match.end()
        if match.lastgroup in ("line", "literal"):
            continue
        if match.group("block") is not None:
            depth = 1
            while depth and (delimiter := block_delimiter.search(source, index)):
                depth += 1 if delimiter.group() == "/*" else -1
                index = delimiter.end()
            if depth:
                return
        elif match.group("raw") is not None:
            closing = '"' + match.group("hashes")
            end = source.find(closing, index)
            if end == -1:
                return
            index = end + len(closing)
        else:
            yield match.group(), match.start()


def crate_module_parts(file_path):
    """Module path of a Rust file relative to its crate `src/` directory.

    The logical path inside the repository decides first, so a source root
    linked to a directory outside the checkout keeps its module path [ORB-33940].
    Otherwise the resolved path decides, bounded to the repository so an
    ancestor `src` above the checkout never counts [ORB-33918].
    """
    for path, root in ((file_path, repo_root_path), (file_path.resolve(), repo_root_resolved)):
        for parent in path.parents:
            if parent == root or not parent.is_relative_to(root):
                break
            if parent.name != "src":
                continue
            names = list(path.relative_to(parent).with_suffix("").parts)
            if names and names[-1] == "mod":
                names.pop()
            return names
    return None


def name_at(tokens, index):
    """Return the name at `index` and the index after it.

    `r#name` stays split into `r`, `#` and `name` here, as `inline_module_suffixes`
    expects. It names the same item as `name`, so the raw spelling joins back
    [ORB-32630], as `module_paths_into` reads it [ORB-26107].
    """
    if (tokens[index][0] == "r" and index + 2 < len(tokens)
            and tokens[index + 1][0] == "#" and identifier.fullmatch(tokens[index + 2][0])):
        return tokens[index + 2][0], index + 3
    return tokens[index][0], index + 1


def use_tree(tokens, index, prefix=(), aliases=None):
    """Expand relative paths, carrying the prefix through nested use groups.

    When `aliases` is a list, each binding appends `(path, name)`: a `path as name`
    rename, or an unaliased `path` that binds its last segment (`self` binds the
    parent's name; a glob binds nothing).
    """
    paths = []
    while index + 1 < len(tokens):
        name, after = name_at(tokens, index)
        if after >= len(tokens) or tokens[after][0] != "::":
            break
        prefix += (name,)
        index = after + 1
    if index < len(tokens) and tokens[index][0] == "{":
        index += 1
        while index < len(tokens) and tokens[index][0] != "}":
            member_paths, index = use_tree(tokens, index, prefix, aliases)
            paths.extend(member_paths)
            if index < len(tokens) and tokens[index][0] == ",":
                index += 1
            else:
                break
        if index < len(tokens) and tokens[index][0] == "}":
            index += 1
    elif index < len(tokens):
        name, index = name_at(tokens, index)
        paths.append(prefix + (name,))
        if index < len(tokens) and tokens[index][0] == "as":
            index += 1
            if index < len(tokens):
                alias, index = name_at(tokens, index)
                if aliases is not None:
                    aliases.append((paths[-1], alias))
        elif aliases is not None:
            bound = paths[-1][-2:-1] if paths[-1][-1] == "self" else paths[-1][-1:]
            if bound and bound[0] != "*":
                aliases.append((paths[-1], bound[0]))
    return paths, index


def inline_module_suffixes(tokens):
    """Extra module names at each token from inline `mod name { … }` items.

    A `mod name { … }` item adds a segment wherever it sits inside module or
    block braces, including inside a function body, because the compiler gives
    it its own module. Tokens inside an attribute, `macro_rules!` definition,
    non-item built-in macro (such as `stringify!`), discarding/wrapper-stripping
    macro arm, or non-macro `(...)`/`[...]` delimiters do not declare inline
    modules, while item-preserving macro invocations keep lexical module depth
    through their emitted arguments. This tokenizer spells a raw identifier as
    `r`, `#`, then the name.

    Matching a macro arm is bounded by a step budget and by a nesting cap. An
    arm that exceeds either does not match. An invocation that no arm matches
    takes the summary of its arms: non-item when no arm emits items or every
    arm strips its module braces, otherwise item-preserving. A large
    pass-through invocation therefore keeps its lexical module depth instead of
    aborting the scan.
    """
    ident = identifier
    keywords = {
        "as", "async", "await", "break", "const", "continue", "crate", "dyn",
        "else", "enum", "extern", "false", "fn", "for", "if", "impl", "in",
        "let", "loop", "match", "mod", "move", "mut", "pub", "ref", "return",
        "self", "Self", "static", "struct", "super", "trait", "true", "type",
        "unsafe", "use", "where", "while", "yield", "try",
    }
    matching = {"(": ")", "[": "]", "{": "}"}
    non_item_macros = {
        "stringify", "concat", "concat_idents", "env", "option_env",
        "include", "include_str", "include_bytes", "file", "line",
        "column", "module_path", "format_args", "format_args_nl",
        "asm", "global_asm", "naked_asm", "cfg", "compile_error",
        "panic", "assert", "assert_eq", "assert_ne", "debug_assert",
        "debug_assert_eq", "debug_assert_ne", "print", "println",
        "eprint", "eprintln", "write", "writeln", "format", "vec",
        "todo", "unimplemented", "unreachable", "matches",
        "log_syntax", "trace_macros", "quote",
    }
    match_nesting_limit = 200

    def find_matching_close(seq, open_index):
        stack = [matching[seq[open_index][0]]]
        cursor = open_index + 1
        while cursor < len(seq):
            tok = seq[cursor][0]
            if tok in matching:
                stack.append(matching[tok])
            elif tok in (")", "]", "}") and tok in stack:
                while stack:
                    expected = stack.pop()
                    if expected == tok:
                        break
                if not stack:
                    return cursor
            cursor += 1
        return None

    def read_ident(seq, cursor, limit):
        if cursor >= limit or not ident.fullmatch(seq[cursor][0]):
            return None, cursor
        name = seq[cursor][0]
        if (name == "r" and cursor + 2 < limit and seq[cursor + 1][0] == "#"
                and ident.fullmatch(seq[cursor + 2][0])):
            return "r#" + seq[cursor + 2][0], cursor + 3
        if name in keywords:
            return None, cursor
        return name, cursor + 1

    def macro_name_at(seq, end_index, allow_keywords=False):
        if end_index < 0 or not ident.fullmatch(seq[end_index][0]):
            return None, end_index
        if (end_index >= 2 and seq[end_index - 1][0] == "#"
                and seq[end_index - 2][0] == "r"):
            return "r#" + seq[end_index][0], end_index - 2
        tok = seq[end_index][0]
        if not allow_keywords and tok in keywords:
            return None, end_index
        return tok, end_index

    def is_local_macro_start(seq, name_start):
        if name_start == 0 or seq[name_start - 1][0] != "::":
            return True
        return (name_start >= 2 and seq[name_start - 2][0] == "self"
                and (name_start == 2 or seq[name_start - 3][0] != "::"))

    def is_attr_open(seq, delim_index):
        if seq[delim_index][0] != "[" or delim_index < 1:
            return False
        if seq[delim_index - 1][0] == "#":
            return True
        return (delim_index >= 2 and seq[delim_index - 1][0] == "!"
                and seq[delim_index - 2][0] == "#")

    def macro_rules_def_name(seq, delim_index):
        if delim_index < 3:
            return None
        m_name, name_start = macro_name_at(seq, delim_index - 1, allow_keywords=True)
        if m_name is None or name_start < 2:
            return None
        if seq[name_start - 1][0] == "!" and seq[name_start - 2][0] == "macro_rules":
            return m_name
        return None

    def opened_module(seq, mod_index, allow_metavar=False):
        cursor = mod_index + 1
        limit = len(seq)
        if allow_metavar and cursor + 1 < limit and seq[cursor][0] == "$" and ident.fullmatch(seq[cursor + 1][0]):
            mod_key = ("var", seq[cursor + 1][0])
            cursor += 2
        else:
            if cursor >= limit or not ident.fullmatch(seq[cursor][0]):
                return None
            mod_name = seq[cursor][0]
            cursor += 1
            if (mod_name == "r" and cursor + 1 < limit and seq[cursor][0] == "#"
                    and ident.fullmatch(seq[cursor + 1][0])):
                mod_name = seq[cursor + 1][0]
                cursor += 2
            mod_key = ("lit", mod_name) if allow_metavar else mod_name
        if cursor < limit and seq[cursor][0] == "{":
            return mod_key, cursor
        return None

    def parse_macro_arms(body):
        arms = []
        cursor = 0
        limit = len(body)
        while cursor < limit:
            if body[cursor][0] == ";":
                cursor += 1
                continue
            if body[cursor][0] not in matching:
                break
            m_close = find_matching_close(body, cursor)
            if m_close is None or m_close + 2 >= limit:
                break
            if body[m_close + 1][0] != "=" or body[m_close + 2][0] != ">":
                break
            t_open = m_close + 3
            if t_open >= limit or body[t_open][0] not in matching:
                break
            t_close = find_matching_close(body, t_open)
            if t_close is None:
                break
            arms.append((body[cursor + 1:m_close], body[t_open + 1:t_close]))
            cursor = t_close + 1
            if cursor < limit and body[cursor][0] == ";":
                cursor += 1
        return arms

    def visible_macro(scope_stack, name):
        for scope in reversed(scope_stack):
            if name in scope:
                return scope[name]
        return None

    def analyze_transcriber(transcriber, scope_stack, visiting):
        emitted_vars = {}
        forwarded = {}
        seen_lit_mod = False
        t_mods = []
        t_frames = []
        t_opens = {}
        limit = len(transcriber)
        idx = 0
        while idx < limit:
            tok = transcriber[idx][0]
            in_non_item = bool(t_frames) and t_frames[-1][1]
            in_item_ctx = (not t_frames) or t_frames[-1][3]
            if (tok == "mod" and not in_non_item and in_item_ctx
                    and (idx == 0 or transcriber[idx - 1][0] not in ("::", "#"))):
                opened = opened_module(transcriber, idx, allow_metavar=True)
                if opened is not None:
                    t_opens[opened[1]] = opened[0]
                    seen_lit_mod = True
            if (tok == "$" and idx + 1 < limit and ident.fullmatch(transcriber[idx + 1][0])
                    and not in_non_item and in_item_ctx):
                var_name = transcriber[idx + 1][0]
                if idx == 0 or transcriber[idx - 1][0] != "mod":
                    emitted_vars.setdefault(var_name, set()).add(tuple(t_mods))
            if tok in matching:
                is_rep = tok == "(" and idx >= 1 and transcriber[idx - 1][0] == "$"
                is_meta_expr = tok == "{" and idx >= 1 and transcriber[idx - 1][0] == "$"
                if is_rep:
                    t_frames.append((matching[tok], in_non_item, None, in_item_ctx))
                    idx += 1
                    continue
                non_item = in_non_item or is_meta_expr or is_attr_open(transcriber, idx)
                if not non_item and macro_rules_def_name(transcriber, idx) is not None:
                    non_item = True
                is_item_macro = False
                if not non_item and idx >= 2 and transcriber[idx - 1][0] == "!":
                    m_name, m_start = macro_name_at(transcriber, idx - 2)
                    if m_name is not None:
                        short = m_name[2:] if m_name.startswith("r#") else m_name
                        if short in non_item_macros:
                            non_item = True
                        elif is_local_macro_start(transcriber, m_start):
                            target_arms = visible_macro(scope_stack, m_name)
                            if target_arms is not None and m_name not in visiting:
                                t_close = find_matching_close(transcriber, idx)
                                sub = transcriber[idx + 1:t_close] if t_close is not None else []
                                if (len(sub) == 2 and sub[0][0] == "$"
                                        and ident.fullmatch(sub[1][0])):
                                    forwarded.setdefault(sub[1][0], []).append(m_name)
                                elif (len(sub) == 6 and sub[0][0] == "$" and sub[1][0] == "("
                                      and sub[2][0] == "$" and ident.fullmatch(sub[3][0])
                                      and sub[4][0] == ")" and sub[5][0] in ("*", "+")):
                                    forwarded.setdefault(sub[3][0], []).append(m_name)
                                target_info = summarize_macro(
                                    m_name, target_arms, scope_stack, visiting | {m_name}
                                )
                                if not target_info["can_emit_items"]:
                                    non_item = True
                                else:
                                    is_item_macro = True
                            else:
                                is_item_macro = True
                        else:
                            is_item_macro = True
                mod_item = t_opens.get(idx) if (tok == "{" and not non_item) else None
                if mod_item is not None:
                    t_mods.append(mod_item)
                allows_item = (not non_item) and (tok == "{" or is_item_macro)
                t_frames.append((matching[tok], non_item, mod_item, allows_item))
            elif tok in (")", "]", "}") and any(frame[0] == tok for frame in t_frames):
                while t_frames:
                    close, _, mod_item, _ = t_frames.pop()
                    if mod_item is not None:
                        t_mods.pop()
                    if close == tok:
                        break
            idx += 1
        return {
            "emitted_vars": emitted_vars,
            "forwarded": forwarded,
            "has_item_output": bool(emitted_vars) or seen_lit_mod,
        }

    def parse_matcher(seq):
        nodes = []
        idx = 0
        limit = len(seq)
        while idx < limit:
            tok = seq[idx][0]
            if tok == "$" and idx + 1 < limit and seq[idx + 1][0] == "(":
                close = find_matching_close(seq, idx + 1)
                if close is None:
                    return None
                children = parse_matcher(seq[idx + 2:close])
                if children is None:
                    return None
                cursor = close + 1
                sep = None
                if cursor + 1 < limit and seq[cursor + 1][0] in ("*", "+"):
                    sep = seq[cursor][0]
                    op = seq[cursor + 1][0]
                    cursor += 2
                elif cursor < limit and seq[cursor][0] in ("*", "+", "?"):
                    op = seq[cursor][0]
                    cursor += 1
                else:
                    return None
                nodes.append(("rep", children, sep, op))
                idx = cursor
            elif tok == "$" and idx + 3 < limit and ident.fullmatch(seq[idx + 1][0]) and seq[idx + 2][0] == ":":
                nodes.append(("var", seq[idx + 1][0], seq[idx + 3][0]))
                idx += 4
            elif tok in matching:
                close = find_matching_close(seq, idx)
                if close is None:
                    return None
                children = parse_matcher(seq[idx + 1:close])
                if children is None:
                    return None
                mod_key = None
                if tok == "{" and len(nodes) >= 2 and nodes[-2] == ("lit", "mod"):
                    prev = nodes[-1]
                    if prev[0] == "var" and prev[2] == "ident":
                        mod_key = ("var", prev[1])
                    elif prev[0] == "lit":
                        mod_key = ("lit", prev[1])
                nodes.append(("group", matching[tok], children, mod_key))
                idx = close + 1
            else:
                nodes.append(("lit", tok))
                idx += 1
        return nodes

    def collect_pattern_vars(nodes):
        out = set()
        for node in nodes:
            if node[0] == "var":
                out.add(node[1])
            elif node[0] in ("group", "rep"):
                out |= collect_pattern_vars(node[1] if node[0] == "rep" else node[2])
        return out

    def consume_item(arg, ai, end_ai):
        cur = ai
        while cur + 1 < end_ai and arg[cur][0] == "#":
            b_idx = cur + 1 if arg[cur + 1][0] == "[" else (
                cur + 2 if cur + 2 < end_ai and arg[cur + 1][0] == "!" and arg[cur + 2][0] == "[" else -1
            )
            if b_idx == -1:
                break
            close = find_matching_close(arg, b_idx)
            if close is None or close >= end_ai:
                return None
            cur = close + 1
        if cur < end_ai and arg[cur][0] == "pub":
            cur += 1
            if cur < end_ai and arg[cur][0] == "(":
                close = find_matching_close(arg, cur)
                if close is None or close >= end_ai:
                    return None
                cur = close + 1
        is_use = cur < end_ai and arg[cur][0] == "use"
        while cur < end_ai:
            tok = arg[cur][0]
            if tok == ";":
                return cur + 1
            if tok in matching:
                close = find_matching_close(arg, cur)
                if close is None or close >= end_ai:
                    return None
                if tok == "{" and not is_use:
                    if close + 1 < end_ai and arg[close + 1][0] == ";":
                        return close + 2
                    return close + 1
                cur = close + 1
            else:
                cur += 1
        return None

    def candidate_var_ends(frag, arg, ai, end_ai, next_lit):
        if frag == "ident":
            _, nxt = read_ident(arg, ai, end_ai)
            return [nxt] if nxt > ai else []
        if frag == "tt":
            if ai >= end_ai:
                return []
            if arg[ai][0] in matching:
                close = find_matching_close(arg, ai)
                return [close + 1] if close is not None and close < end_ai else []
            return [ai + 1]
        if frag == "block":
            if ai < end_ai and arg[ai][0] == "{":
                close = find_matching_close(arg, ai)
                return [close + 1] if close is not None and close < end_ai else []
            return []
        if frag == "lifetime":
            if ai + 1 < end_ai and arg[ai][0] == "'" and ident.fullmatch(arg[ai + 1][0]):
                return [ai + 2]
            return []
        if frag == "vis":
            ends = []
            if ai < end_ai and arg[ai][0] == "pub":
                if ai + 1 < end_ai and arg[ai + 1][0] == "(":
                    close = find_matching_close(arg, ai + 1)
                    if close is not None and close < end_ai:
                        ends.append(close + 1)
                ends.append(ai + 1)
            ends.append(ai)
            return ends
        if frag == "item":
            nxt = consume_item(arg, ai, end_ai)
            return [nxt] if nxt is not None else []
        if frag == "stmt":
            nxt = consume_item(arg, ai, end_ai)
            if nxt is not None:
                return [nxt]
            return [end_ai] if next_lit is None and ai < end_ai else []
        if next_lit is None:
            return [end_ai] if ai < end_ai else []
        ends = []
        cur = ai
        while cur < end_ai:
            if cur > ai and arg[cur][0] == next_lit:
                ends.append(cur)
            if arg[cur][0] in matching:
                close = find_matching_close(arg, cur)
                if close is None or close >= end_ai:
                    break
                cur = close + 1
            else:
                cur += 1
        return ends

    def match_nodes(nodes, ni, arg, ai, end_ai, base_offset, bindings, mod_matches, steps, on_done):
        steps[0] += 1
        if steps[0] > 10000 or steps[1] >= match_nesting_limit:
            return False
        steps[1] += 1
        try:
            return match_step(nodes, ni, arg, ai, end_ai, base_offset,
                              bindings, mod_matches, steps, on_done)
        finally:
            steps[1] -= 1

    def match_step(nodes, ni, arg, ai, end_ai, base_offset, bindings, mod_matches, steps, on_done):
        if ni == len(nodes):
            return on_done(ai)
        node = nodes[ni]
        kind = node[0]
        if kind == "lit":
            if ai < end_ai and arg[ai][0] == node[1]:
                return match_nodes(
                    nodes, ni + 1, arg, ai + 1, end_ai, base_offset,
                    bindings, mod_matches, steps, on_done,
                )
            return False
        if kind == "group":
            close_delim, children, mod_key = node[1:]
            if ai >= end_ai or matching.get(arg[ai][0]) != close_delim:
                return False
            g_end = find_matching_close(arg, ai)
            if g_end is None or g_end >= end_ai:
                return False
            saved_mods = len(mod_matches)
            saved_binds = {k: list(v) for k, v in bindings.items()}

            def after_group(inner_end):
                if inner_end != g_end:
                    return False
                if mod_key is not None:
                    mod_matches.append((mod_key, base_offset + ai, collect_pattern_vars(children)))
                return match_nodes(
                    nodes, ni + 1, arg, g_end + 1, end_ai, base_offset,
                    bindings, mod_matches, steps, on_done,
                )

            if match_nodes(children, 0, arg, ai + 1, g_end, base_offset, bindings, mod_matches, steps, after_group):
                return True
            del mod_matches[saved_mods:]
            bindings.clear()
            bindings.update(saved_binds)
            return False
        if kind == "var":
            var_name, frag = node[1], node[2]
            next_lit = nodes[ni + 1][1] if (ni + 1 < len(nodes) and nodes[ni + 1][0] == "lit") else None
            for nxt in candidate_var_ends(frag, arg, ai, end_ai, next_lit):
                bindings.setdefault(var_name, []).append((base_offset + ai, base_offset + nxt))
                if match_nodes(
                        nodes, ni + 1, arg, nxt, end_ai, base_offset,
                        bindings, mod_matches, steps, on_done,
                ):
                    return True
                bindings[var_name].pop()
                if not bindings[var_name]:
                    del bindings[var_name]
            return False
        if kind == "rep":
            children, sep, op = node[1:]

            def try_rep(cur_ai, count):
                if op == "?" and count > 1:
                    return False
                if (op != "+" or count >= 1) and match_nodes(
                        nodes, ni + 1, arg, cur_ai, end_ai, base_offset,
                        bindings, mod_matches, steps, on_done,
                ):
                    return True
                if op == "?" and count >= 1:
                    return False
                next_pos = cur_ai
                if count > 0 and sep is not None:
                    if next_pos >= end_ai or arg[next_pos][0] != sep:
                        return False
                    next_pos += 1
                saved_mods = len(mod_matches)
                saved_binds = {k: list(v) for k, v in bindings.items()}

                def after_iter(iter_end):
                    return iter_end > next_pos and try_rep(iter_end, count + 1)

                if match_nodes(
                        children, 0, arg, next_pos, end_ai, base_offset,
                        bindings, mod_matches, steps, after_iter,
                ):
                    return True
                del mod_matches[saved_mods:]
                bindings.clear()
                bindings.update(saved_binds)
                return False

            return try_rep(ai, 0)
        return False

    def summarize_macro(name, arms, scope_stack, visiting):
        can_emit = False
        all_strip = bool(arms)
        for matcher, transcriber in arms:
            t_info = analyze_transcriber(transcriber, scope_stack, visiting)
            if t_info["has_item_output"]:
                can_emit = True
            p_ast = parse_matcher(matcher)
            arm_strips = False
            if p_ast is not None:
                for node in p_ast:
                    if node[0] == "group" and node[3] is not None:
                        cvars = collect_pattern_vars(node[2])
                        if not any(node[3] in mods for v in cvars for mods in t_info["emitted_vars"].get(v, ())):
                            arm_strips = True
                            break
            if not arm_strips and t_info["has_item_output"]:
                all_strip = False
        return {"can_emit_items": can_emit, "all_strip": all_strip}

    def classify_macro_invocation(m_name, arms, arg, base_offset, scope_stack, visiting):
        for matcher, transcriber in arms:
            p_ast = parse_matcher(matcher)
            if p_ast is None:
                continue
            bindings = {}
            mod_matches = []
            steps = [0, 0]
            if not match_nodes(
                    p_ast, 0, arg, 0, len(arg), base_offset, bindings,
                    mod_matches, steps, lambda end: end == len(arg),
            ):
                continue
            t_info = analyze_transcriber(transcriber, scope_stack, visiting)
            if not t_info["has_item_output"]:
                return {"non_item": True, "stripped": set(), "non_item_braces": set(),
                        "non_item_ranges": [], "added_mods": ()}
            emitted_vars = t_info["emitted_vars"]
            stripped = set()
            non_item_braces = set()
            for _, brace_abs, cvars in mod_matches:
                if not any(v in emitted_vars for v in cvars):
                    non_item_braces.add(brace_abs)
                else:
                    stripped.add(brace_abs)
            non_item_ranges = [
                span for v, spans in bindings.items()
                if v not in emitted_vars
                for span in spans
            ]
            for v, targets in t_info["forwarded"].items():
                spans = bindings.get(v, ())
                if not spans:
                    continue
                span_start, span_end = spans[0][0], spans[-1][1]
                sub_arg = tokens[span_start:span_end]
                for target_name in targets:
                    if target_name in visiting:
                        continue
                    target_arms = visible_macro(scope_stack, target_name)
                    if target_arms is None:
                        continue
                    sub_res = classify_macro_invocation(
                        target_name, target_arms, sub_arg, span_start,
                        scope_stack, visiting | {target_name}
                    )
                    if sub_res["non_item"]:
                        non_item_ranges.append((span_start, span_end))
                    stripped |= sub_res["stripped"]
                    non_item_braces |= sub_res["non_item_braces"]
                    non_item_ranges.extend(sub_res["non_item_ranges"])

            def resolved_mod_prefix(mods):
                prefix = []
                for kind, name in mods:
                    if kind == "lit":
                        prefix.append(name)
                        continue
                    spans = bindings.get(name, ())
                    bound_names = []
                    for span_start, span_end in spans:
                        bound_name, bound_end = read_ident(tokens, span_start, span_end)
                        if bound_name is None or bound_end != span_end:
                            bound_names = []
                            break
                        bound_names.append(bound_name)
                    if bound_names and all(bound_name == bound_names[0]
                                           for bound_name in bound_names):
                        prefix.append(bound_names[0])
                    else:
                        prefix.append(f"${name}")
                return tuple(prefix)

            added_mods = ()
            emitted_prefixes = [
                resolved_mod_prefix(mods)
                for v in emitted_vars if v in bindings
                for mods in emitted_vars[v]
            ]
            if (emitted_prefixes
                    and emitted_prefixes[0]
                    and all(len(prefix) == len(emitted_prefixes[0])
                            for prefix in emitted_prefixes)):
                added_mods = tuple(
                    emitted_prefixes[0][level]
                    if all(prefix[level] == emitted_prefixes[0][level]
                           for prefix in emitted_prefixes)
                    else "$mod"
                    for level in range(len(emitted_prefixes[0]))
                )
            return {
                "non_item": False,
                "stripped": stripped,
                "non_item_braces": non_item_braces,
                "non_item_ranges": non_item_ranges,
                "added_mods": added_mods,
            }
        summary = summarize_macro(m_name, arms, scope_stack, visiting)
        return {
            "non_item": (not summary["can_emit_items"]) or summary["all_strip"],
            "stripped": set(),
            "non_item_braces": set(),
            "non_item_ranges": [],
            "added_mods": (),
        }

    suffixes = []
    extras = []
    frames = []
    top_macros = {}
    opens = {}
    stripped_mod_braces = set()
    non_item_braces = set()
    non_item_ranges = []

    def current_macro_scopes():
        return [top_macros, *(frame[4] for frame in frames if frame[4] is not None)]

    def target_macro_scope():
        for frame in reversed(frames):
            if not frame[1] and not frame[5]:
                return frame[4]
        return top_macros

    def in_non_item_range(pos):
        return any(start <= pos < end for start, end in non_item_ranges)

    for index, (name, _) in enumerate(tokens):
        suffixes.append(tuple(extras))
        in_non_item = (bool(frames) and frames[-1][1]) or in_non_item_range(index)
        in_item_ctx = (not frames) or frames[-1][3]
        if (name == "mod" and not in_non_item and in_item_ctx
                and (index == 0 or tokens[index - 1][0] not in ("::", "#"))):
            opened = opened_module(tokens, index)
            if opened is not None and opened[1] not in stripped_mod_braces:
                opens[opened[1]] = opened[0]
        if name in matching:
            non_item = in_non_item or (name == "{" and index in non_item_braces) or is_attr_open(tokens, index)
            is_item_macro = False
            added_mods = ()
            if not non_item:
                def_name = macro_rules_def_name(tokens, index)
                if def_name is not None:
                    non_item = True
                    close = find_matching_close(tokens, index)
                    if close is not None:
                        target_macro_scope()[def_name] = parse_macro_arms(tokens[index + 1:close])
                elif index >= 2 and tokens[index - 1][0] == "!":
                    m_name, m_start = macro_name_at(tokens, index - 2)
                    if m_name is not None:
                        short = m_name[2:] if m_name.startswith("r#") else m_name
                        if short in non_item_macros:
                            non_item = True
                        elif is_local_macro_start(tokens, m_start):
                            scopes = current_macro_scopes()
                            arms = visible_macro(scopes, m_name)
                            if arms is not None:
                                close = find_matching_close(tokens, index)
                                arg = tokens[index + 1:close] if close is not None else []
                                res = classify_macro_invocation(
                                    m_name, arms, arg, index + 1, scopes, {m_name}
                                )
                                if res["non_item"]:
                                    non_item = True
                                else:
                                    is_item_macro = True
                                    stripped_mod_braces |= res["stripped"]
                                    non_item_braces |= res["non_item_braces"]
                                    non_item_ranges.extend(res["non_item_ranges"])
                                    added_mods = res["added_mods"]
                            else:
                                is_item_macro = True
                        else:
                            is_item_macro = True
            if not non_item and not is_item_macro and name == "{" and index in opens:
                added_mods = (opens[index],)
            extras.extend(added_mods)
            allows_item = (not non_item) and (name == "{" or is_item_macro)
            local_macros = {} if (name == "{" and not non_item and not is_item_macro) else None
            frames.append((matching[name], non_item, added_mods, allows_item, local_macros, is_item_macro))
        elif name in (")", "]", "}") and any(frame[0] == name for frame in frames):
            while frames:
                close, _, added_mods, _, _, _ = frames.pop()
                for _ in added_mods:
                    extras.pop()
                if close == name:
                    break
    return suffixes


def resolve_super_chain(segments, module_parts):
    """Rewrite a leading `super::` chain as a `crate::` path, or None."""
    if module_parts is None or not segments or segments[0] != "super":
        return None
    ups = 0
    while ups < len(segments) and segments[ups] == "super":
        ups += 1
    if ups > len(module_parts):
        return None
    climbed = module_parts[:len(module_parts) - ups]
    return ("crate", *climbed, *segments[ups:])


def get_file(path):
    entry = file_cache.get(path)
    if entry is None:
        source = path.read_text()
        entry = {
            "source": source,
            "lines": source.splitlines(),
            "tokens_split": list(code_tokens(source, token_split_re)),
            "tokens_raw": None,
            "module_parts": crate_module_parts(path),
            "suffixes": None,
            "named_path_data": None,
        }
        file_cache[path] = entry
    return entry


def get_suffixes(entry):
    if entry["suffixes"] is None:
        entry["suffixes"] = inline_module_suffixes(entry["tokens_split"])
    return entry["suffixes"]


def get_named_path_data(entry):
    data = entry["named_path_data"]
    if data is not None:
        return data
    tokens = entry["tokens_split"]
    suffixes = get_suffixes(entry)
    module_parts = entry["module_parts"]
    scopes = []
    stack = []
    for index, (name, _) in enumerate(tokens):
        if name == "}" and stack:
            stack.pop()
        scopes.append(tuple(stack))
        if name == "{":
            stack.append(index)
    located_renames = []
    for index, (name, _) in enumerate(tokens):
        if name != "use":
            continue
        found = []
        use_tree(tokens, index + 1, (), found)
        here = None if module_parts is None else [*module_parts, *suffixes[index]]
        for segments, alias in found:
            if segments[-1] == "self" and len(segments) > 1:
                segments = segments[:-1]
            located_renames.append((segments, alias, scopes[index], suffixes[index]))
            absolute = resolve_super_chain(segments, here)
            if absolute is not None:
                located_renames.append((absolute, alias, scopes[index], suffixes[index]))
    alias_heads = {alias for _, alias, _, _ in located_renames}
    data = (scopes, located_renames, alias_heads)
    entry["named_path_data"] = data
    return data


def run_super_chains_into(args, out, err):
    app = pathlib.Path(args[0])
    module = args[1]
    upper = set(args[2].split("|"))
    mode = args[3]
    include_tests = args[4] == "include-tests"
    exempt = set(args[5].split("|"))
    module_value_collisions = set(args[6].split("|")) - {""}
    crate_root = mode == "crate-root"
    climb_target = [] if crate_root else [app.name]
    path_starts = ("super", "crate")

    target = app / module
    if not target.exists():
        alt = target.with_name(target.name + ".rs") if target.suffix == "" else None
        if alt is not None and alt.is_file():
            target = alt
        else:
            print(f"dependency scan path missing: {app / module}", file=err)
            return 1

    failed = False
    paths = [target] if target.is_file() else sorted_rs_files(target)
    for path in paths:
        rel = path.relative_to(app)
        if str(rel) in exempt:
            continue
        if not include_tests and ("tests" in rel.parts[:-1] or rel.name == "tests.rs"):
            continue
        entry = get_file(path)
        source = entry["source"]
        lines = entry["lines"]
        tokens = entry["tokens_split"]
        if mode == "accessors":
            for index, (name, start) in enumerate(tokens):
                raw_identifier = (index >= 3 and tokens[index - 2][0] == "r"
                                  and tokens[index - 1][0] == "#")
                receiver_index = index - 3 if raw_identifier else index - 1
                if (name not in upper or index < 2 or index + 2 >= len(tokens)
                        or receiver_index < 0 or tokens[receiver_index][0] != "."
                        or tokens[index + 1][0] != "("
                        or tokens[index + 2][0] != ")"):
                    continue
                number = source.count("\n", 0, start) + 1
                print(f"{path}:{number}:{lines[number - 1]}", file=out)
                failed = True
            continue
        if mode == "named-path":
            prefixes = [tuple(name.split("::")) for name in upper]
            module_parts = entry["module_parts"]
            suffixes = get_suffixes(entry)
            scopes, located_renames, alias_heads = get_named_path_data(entry)
            possible_heads = {p[0] for p in prefixes} | alias_heads | {"super"}
            prefix_cache = {}

            def visible_prefixes(at):
                scope, module_suffix = scopes[at], suffixes[at]
                key = (scope, module_suffix)
                if key in prefix_cache:
                    return prefix_cache[key]
                renames = [(segments, alias) for segments, alias, binding_scope, binding_module
                           in located_renames if binding_module == module_suffix
                           and scope[:len(binding_scope)] == binding_scope]
                known = set(prefixes)
                for prefix in prefixes:
                    if len(prefix) < 2:
                        continue
                    heads = {prefix[0]}
                    grown = True
                    while grown:
                        grown = False
                        for segments, alias in renames:
                            if segments[-1] in heads and alias not in heads and alias != "_":
                                heads.add(alias)
                                grown = True
                    known.update((head, *prefix[1:]) for head in heads - {prefix[0]})
                pending = list(known)
                while pending:
                    prefix = pending.pop()
                    for segments, alias in renames:
                        if alias == "_" or prefix[:len(segments)] != segments:
                            continue
                        replacement = (alias, *prefix[len(segments):])
                        if replacement not in known:
                            known.add(replacement)
                            pending.append(replacement)
                prefix_cache[key] = known
                return known

            def matches(segments, at):
                def hit(candidate):
                    root_glob = candidate[-1:] == ("*",) and candidate[:-1] == ("crate",)
                    return any(candidate[:len(prefix)] == prefix
                               or (root_glob and len(prefix) == 2 and prefix[0] == "crate")
                               for prefix in visible_prefixes(at))
                if hit(segments):
                    return True
                here = None if module_parts is None else [*module_parts, *suffixes[at]]
                absolute = resolve_super_chain(segments, here)
                return absolute is not None and hit(absolute)

            for index, (name, start) in enumerate(tokens):
                if name not in possible_heads:
                    continue
                starts_prefix = any(name == prefix[0] for prefix in visible_prefixes(index))
                starts_super = (name == "super" and (index == 0 or tokens[index - 1][0] != "::")
                                and index + 1 < len(tokens) and tokens[index + 1][0] == "::")
                if not starts_prefix and not starts_super:
                    continue
                named_paths, _ = use_tree(tokens, index)
                if any(matches(segments, index) for segments in named_paths):
                    number = source.count("\n", 0, start) + 1
                    print(f"{path}:{number}:{lines[number - 1]}", file=out)
                    failed = True
            continue

        parts = ([] if crate_root and module else [app.name]) + list(rel.with_suffix("").parts)
        if parts[-1] == "mod":
            parts.pop()
        index = 0
        while index + 1 < len(tokens):
            if tokens[index][0] not in path_starts or tokens[index + 1][0] != "::":
                index += 1
                continue
            start = tokens[index][1]
            at = index
            paths_found, index = use_tree(tokens, index)
            for segments in paths_found:
                ups = 0
                while ups < len(segments) and segments[ups] == "super":
                    ups += 1
                if segments[0] == "crate":
                    absolute = segments[1:] if crate_root else segments[2:]
                    named = (len(absolute) > 0 and absolute[0] in upper
                             and (crate_root or segments[1:2] == (app.name,)))
                else:
                    suffixes = get_suffixes(entry)
                    here = [*parts, *suffixes[at]]
                    climbed = here[: max(len(here) - ups, 0)]
                    resolved = [*climbed, *segments[ups:]]
                    depth = len(climb_target)
                    named = (len(climbed) <= depth
                             and resolved[:depth] == climb_target
                             and len(resolved) > depth
                             and resolved[depth] in upper)
                if named and crate_root:
                    root_path = absolute if segments[0] == "crate" else resolved
                    if (len(root_path) > 1 and root_path[0] in module_value_collisions
                            and (root_path[1] == "*" or identifier.fullmatch(root_path[1]))):
                        named = False
                if named:
                    number = source.count("\n", 0, start) + 1
                    print(f"{path}:{number}:{lines[number - 1]}", file=out)
                    failed = True
                    break
    return 1 if failed else 0


def raw_segment_name(token_text):
    return token_text.removeprefix("r#")


def raw_use_tree(tokens, index, prefix=()):
    paths = []
    while index + 1 < len(tokens) and tokens[index + 1][0] == "::":
        prefix += (raw_segment_name(tokens[index][0]),)
        index += 2
    if index < len(tokens) and tokens[index][0] == "{":
        index += 1
        while index < len(tokens) and tokens[index][0] != "}":
            member_paths, index = raw_use_tree(tokens, index, prefix)
            paths.extend(member_paths)
            if index < len(tokens) and tokens[index][0] == ",":
                index += 1
            else:
                break
        if index < len(tokens) and tokens[index][0] == "}":
            index += 1
    elif index < len(tokens):
        paths.append(prefix + (raw_segment_name(tokens[index][0]),))
        index += 1
        if index < len(tokens) and tokens[index][0] == "as":
            index += 2
    return paths, index


def get_raw_tokens(entry):
    tokens = entry["tokens_raw"]
    if tokens is None:
        tokens = list(code_tokens(entry["source"], token_raw_re))
        entry["tokens_raw"] = tokens
    return tokens


def run_module_paths_into(args, out, err):
    root = pathlib.Path(args[0])
    module = args[1]
    forbidden = set(args[2].split("|"))
    forbidden_identifier = args[3]
    target = root / module
    if not target.exists():
        print(f"dependency scan path missing: {target}", file=err)
        return 1
    failed = False
    for path, _ in production_files(target, root):
        entry = get_file(path)
        source = entry["source"]
        lines = entry["lines"]
        tokens = get_raw_tokens(entry)
        reported = set()

        def report(start):
            nonlocal failed
            number = source.count("\n", 0, start) + 1
            if number in reported:
                return
            reported.add(number)
            print(f"{path}:{number}:{lines[number - 1]}", file=out)
            failed = True

        for index, (name, start) in enumerate(tokens):
            if name != "use":
                continue
            imported, _ = raw_use_tree(tokens, index + 1)
            if any(segment in forbidden for segments in imported for segment in segments):
                report(start)
        for index, (name, start) in enumerate(tokens):
            segment = raw_segment_name(name)
            if segment == forbidden_identifier:
                report(start)
            if segment not in forbidden:
                continue
            previous = tokens[index - 1][0] if index else ""
            following = tokens[index + 1][0] if index + 1 < len(tokens) else ""
            if previous == "::" or following == "::":
                report(start)
    return 1 if failed else 0


def run_validation_facade_paths(args, out, err):
    """Only direct lower-layer paths are legal inside the validation layers."""
    source, prefix, *layers = args
    path = pathlib.Path(source)
    if not path.is_file():
        print(f"dependency scan path missing: {path}", file=err)
        return 1
    entry = get_file(path)
    tokens = entry["tokens_split"]
    # Resolve grouped imports and renames at the facade. These names can also
    # be reached by climbing to validation with super:: or by a crate alias.
    names = set(get_named_path_data(entry)[2])
    for index, (name, _) in enumerate(tokens[:-1]):
        if name in ("mod", "struct", "enum", "trait", "type", "fn", "const"):
            names.add(tokens[index + 1][0])
    blocked = ["crate::validation", f"{prefix}::*"]
    blocked.extend(f"{prefix}::{name}" for name in sorted(names.difference(layers)))
    print("|".join(blocked), file=out)
    return 0


def run_vcs_reexport_paths(args, out, err):
    """Print each re-exported path that hands VCS subject `args[1]` an item it may not use.

    The VCS root, `executor::automation` and the crate root re-export items of
    the subjects, so the path names no subject. Follow each binding to the
    subject that owns it. An item the VCS root defines itself belongs to no
    subject, and a subject may not use it either. A glob import of any module on
    the way to a refused path would bring the item in unnamed, so print those too.
    """
    src, subject, allowed = pathlib.Path(args[0]), args[1], set(args[2].split())
    automation = ("crate", "executor", "automation")
    vcs = (*automation, "vcs")
    vcs_dir = src.joinpath(*vcs[1:])
    facades = (
        (("crate",), src / "lib.rs"),
        (automation, src.joinpath(*automation[1:], "mod.rs")),
        (vcs, vcs_dir / "mod.rs"),
    )
    exported = {}
    for base, path in facades:
        if not path.is_file():
            print(f"dependency scan path missing: {path}", file=err)
            return 1
        for segments, name, _, suffix in get_named_path_data(get_file(path))[1]:
            here = (*base, *suffix)
            if segments[0] == "super":
                continue  # The resolved path is listed beside the raw chain.
            if segments[0] == "self":
                target = (*here, *segments[1:])
            elif segments[0] == "crate":
                target = segments
            else:
                target = (*here, *segments)
            exported.setdefault((*here, name), set()).add(target)
    root = get_file(vcs_dir / "mod.rs")
    root_scopes = get_named_path_data(root)[0]
    owners = {path.stem for path in vcs_dir.iterdir()} - {"mod", "tests"}
    items = ("fn", "const", "static", "struct", "enum", "trait", "type")
    for index, (kind, _) in enumerate(root["tokens_split"][:-1]):
        if kind in items and not root_scopes[index]:
            name, _ = name_at(root["tokens_split"], index + 1)
            owners.add(name)
            exported.setdefault((*vcs, name), set())

    def owners_of(path, seen=frozenset()):
        for length in range(len(path), 0, -1):
            binding = path[:length]
            if binding in seen or not exported.get(binding):
                continue
            return {owner for target in exported[binding]
                    for owner in owners_of((*target, *path[length:]), seen | {binding})}
        return set(path[4:5]) & owners if path[:4] == vcs else set()

    blocked = set()
    for binding in exported:
        if owners_of(binding) - allowed - {subject}:
            blocked.add("::".join(binding))
            blocked.update("::".join((*binding[:end], "*")) for end in range(1, len(binding)))
            if binding[:4] == vcs:
                blocked.add("::".join(binding[3:]))
    print("|".join(sorted(blocked)), file=out)
    return 0


def run_forecast_codebase_uses(args, out, err):
    """Allow task_riskiness_model in unit/backlog_forecast only as the one import and call in assembly.rs."""
    core_src = pathlib.Path(args[0])
    target = core_src / "unit/backlog_forecast"
    if not target.exists():
        print(f"dependency scan path missing: {target}", file=err)
        return 1
    assembly = target / "assembly.rs"
    import_re = re.compile(r"^use crate::app::codebase::task_riskiness_model;$")
    call_re = re.compile(r"^\s+let risk_model = task_riskiness_model\(runtime\)\?;$")
    symbol = "task_riskiness_model"
    hits = []
    for path, _ in production_files(target, core_src):
        entry = get_file(path)
        source = entry["source"]
        lines = entry["lines"]
        for name, start in get_raw_tokens(entry):
            if raw_segment_name(name) == symbol:
                number = source.count("\n", 0, start) + 1
                hits.append((path, number, lines[number - 1]))
    if not hits:
        return 0
    imports = []
    calls = []
    unexpected = []
    for hit in hits:
        path, _, text = hit
        if path == assembly and import_re.match(text):
            imports.append(hit)
        elif path == assembly and call_re.match(text):
            calls.append(hit)
        else:
            unexpected.append(hit)
    for path, number, text in unexpected:
        print(f"{path}:{number}:{text}", file=out)
    if len(imports) != 1 or len(calls) != 1:
        for path, number, text in imports[1:] + calls[1:]:
            print(f"{path}:{number}:{text}", file=out)
        if not imports:
            print(f"{assembly}: missing `use crate::app::codebase::task_riskiness_model;`", file=out)
        if not calls:
            print(f"{assembly}: missing `let risk_model = task_riskiness_model(runtime)?;`", file=out)
        return 1
    return 1 if unexpected else 0


HANDLERS = {
    "validation_facade_paths": run_validation_facade_paths,
    "vcs_reexport_paths": run_vcs_reexport_paths,
    "super_chains_into": run_super_chains_into,
    "module_paths_into": run_module_paths_into,
    "forecast_codebase_uses": run_forecast_codebase_uses,
}


def read_nul_field(rf):
    buf = bytearray()
    while True:
        b = rf.read(1)
        if not b:
            return None
        if b == b"\0":
            return buf.decode("utf-8", "surrogateescape")
        buf.extend(b)


with open(req_fifo, "rb") as rf, open(resp_fifo, "w", encoding="utf-8") as wf:
    wf.write("READY\n")
    wf.flush()
    while True:
        raw_count = read_nul_field(rf)
        if raw_count is None:
            break
        argc = int(raw_count)
        argv = []
        eof = False
        for _ in range(argc):
            field = read_nul_field(rf)
            if field is None:
                eof = True
                break
            argv.append(field)
        if eof or argv == ["__QUIT__"]:
            break
        cmd = argv[0]
        out_buf = io.StringIO()
        err_buf = io.StringIO()
        status = HANDLERS[cmd](argv[1:], out_buf, err_buf)
        out_s = out_buf.getvalue()
        err_s = err_buf.getvalue()
        if out_s:
            with open(out_path, "w", encoding="utf-8") as f:
                f.write(out_s)
        if err_s:
            with open(err_path, "w", encoding="utf-8") as f:
                f.write(err_s)
        wf.write(f"{status}\t{1 if out_s else 0}\t{1 if err_s else 0}\n")
        wf.flush()
PY
  # The inherited read-write anchor cannot block on open if the parent dies.
  # It also supplies a startup failure sentinel before READY was sent.
  printf 'DEAD:%s\n' "$rc" >&6 2>/dev/null || true
) &
worker_pid=$!
exec 7>"$req_fifo"
exec 8<"$resp_fifo"
if ! IFS= read -r worker_ready <&8 || [[ "$worker_ready" != READY ]]; then
  echo "dependency worker failed to start: ${worker_ready:-eof}" >&2
  exit 1
fi
exec 5>&- 6>&-

worker_call() {
  local argc=$# arg rc has_out has_err
  # A dead worker leaves a readerless FIFO. Isolate SIGPIPE from the main
  # shell so its EXIT trap can close descriptors and reap the wrapper.
  if ! ( printf '%s\0' "$argc" >&7 || exit 1
    for arg in "$@"; do
      printf '%s\0' "$arg" >&7 || exit 1
    done
  ) 2>/dev/null; then
    echo "dependency worker failed: request pipe closed" >&2
    exit 1
  fi
  if ! IFS=$'\t' read -r rc has_out has_err <&8 || [[ ! "$rc" =~ ^[0-9]+$ ]]; then
    echo "dependency worker failed: ${rc:-eof}" >&2
    exit 1
  fi
  if [[ "$has_out" == "1" ]]; then
    cat "$worker_out"
  fi
  if [[ "$has_err" == "1" ]]; then
    cat "$worker_err" >&2
  fi
  return "$rc"
}

# Print every `super::` path or use-tree in production code under module `$2`
# of the directory `$1` that climbs out of it and names one of the
# `|`-separated modules `$3`; exit nonzero when one is found. With `$4` set to `crate-root`, `$1` is any layer under
# the crate source and the modules are crate-root modules: a `super::` chain counts
# when it climbs out to the crate root, and a `crate::` path or use-tree counts too
# [ORB-22005]. Without it, `$1` is a layer directory: a `super::` chain counts
# when it climbs to that layer, and an absolute `crate::<layer>::<module>`
# path or use-tree counts too, however it is grouped.
# With `$4` set to `named-path`, match the `|`-separated path prefixes `$3`
# anywhere in code, including grouped trees, while preserving comments and
# literals as non-dependencies. A single name matches that identifier alone.
# In every mode a leading `super::` chain is resolved from the lexical module:
# the file's path plus each enclosing inline `mod`. Two `super` segments
# inside `mod nested` in `unit/probe.rs` land on `unit`, so they do not match
# `crate::adapter`. The same chain at file depth, or one more `super` inside
# that module, does.
# With `$5` set to `include-tests`, also scan sibling test modules.
super_chains_into() {
  worker_call super_chains_into "$1" "$2" "$3" "${4:-}" "${5:-}" "${6:-}" "${7:-}"
}

# orbit-core is one crate, but its internal boundaries are directional too.
# The runtime kernel lives in orbit-runtime, which cannot reach Core's use
# cases or adapters (the dependency policy above); composition is the only
# owner allowed to join resolved config, bootstrap, runtime construction, and
# adapter registration.
# Grouped `use crate::{adapter::…}` trees count as an import too.
# Config path primitives are below alias and operation, which must not
# depend on layered admission. The leaf may only use TOML and std.
config_src="$repo_root/crates/orbit-config/src"
# These are policy owners, not optional files. A rename must update the rule,
# rather than silently dropping that boundary from the scan.
for module in alias.rs seeding.rs document/paths.rs crew operation provider_limit \
  layering plugin_enablement.rs unknown.rs resolved/compatibility.rs document/io.rs \
  registry crew_defaults.rs; do
  if [[ ! -e "$config_src/$module" ]]; then
    echo "dependency scan path missing: $config_src/$module" >&2
    exit 1
  fi
done
for module in alias.rs operation; do
  if ! super_chains_into "$config_src" "$module" layering crate-root; then
    echo "orbit-config ${module} must not name layering"
    fail=1
  fi
done
# Layering builds ResolvedConfig through its admission constructors, so the
# resolved view stays below it: `ResolvedConfig::load` is defined beside the
# layered loader, and no production resolved module names layering, directly,
# in a grouped `use`, under an alias, or through a crate-root re-export.
config_layering_names='layering|ConfigFallback|ConfigValueSource|ConfigValueSourceKind|ConfigValueState|EffectiveConfig|EffectiveConfigValue|ShadowReason|ShadowedConfigValue|load_effective_config|load_layered_resolved|LoadedResolvedConfig'
if ! super_chains_into "$config_src" resolved "$config_layering_names" crate-root; then
  echo "orbit-config resolved must not name layering; define layered entry points in layering"
  fail=1
fi
# [ORB-22707] The leaf also owns the typed path read, so it may use serde and
# orbit-common's error and redaction, but never a sibling module.
if dependency_matches -n '\b(crate|super|self)::|^[[:space:]]*extern crate[[:space:]]' "$config_src/document/paths.rs"; then
  echo "orbit-config document/paths must remain a TOML/serde/orbit-common/std leaf"
  fail=1
fi
if dependency_matches -n '^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?use[[:space:]]' "$config_src/document/paths.rs" |
  grep -vE '[[:space:]]use[[:space:]]+(std|toml|serde|orbit_common)::|:use[[:space:]]+(std|toml|serde|orbit_common)::'; then
  echo "orbit-config document/paths must remain a TOML/serde/orbit-common/std leaf"
  fail=1
fi

# [ORB-22707] The key registry sits above the domain admission modules whose
# admitters and choices its key table calls. Those modules read TOML through
# document::paths and leave snapshot projections to registry/settings, so none
# names the registry; its crate-root re-exports count as the same edge.
config_registry_names='registry|AutoConcurrencySettings|CONFIG_KEY_REGISTRY|ConfigKeyDescriptor|ConfigKeyTier|ConfigSection|ConfigSnapshot|ExperimentSettings|ExploreBriefSettings|ExploreSettings|MachineSettings|MidRunSteeringSettings|NoticeKindHours|NoticeSettings|RegressionRiskSettings|ResourceThrottleSettings|WorkerContainmentSettings|admit_config_key|admit_settable_config_key|config_key_options|describe_config_key|immutable_key_note|is_global_only_key'
for module in alias.rs seeding.rs crew operation provider_limit; do
  if ! super_chains_into "$config_src" "$module" "$config_registry_names" crate-root; then
    echo "orbit-config ${module} must not name the registry; read TOML through document::paths"
    fail=1
  fi
done

# [ORB-22315] File reads and path admission live in the document::io leaf, below
# loading and diagnostics and below the mutable ConfigStore those modules must
# not reach. The crate-root re-exports of the store's types count as the same
# edge. The leaf itself uses only std and orbit-common: no sibling module and no
# TOML or serde parsing.
config_store_names='store|ConfigStore|ConfigScope|WorkspaceInitMode'
for module in layering plugin_enablement.rs unknown.rs seeding.rs; do
  if ! super_chains_into "$config_src" "$module" "$config_store_names" crate-root; then
    echo "orbit-config ${module} must not name the store; read through document::io"
    fail=1
  fi
done
if ! super_chains_into "$config_src" resolved/compatibility.rs store crate-root; then
  echo "orbit-config resolved/compatibility must read through document::io, not the store"
  fail=1
fi
if dependency_matches -n '\b(crate|super|self|toml|toml_edit|serde)::|^[[:space:]]*extern crate[[:space:]]' "$config_src/document/io.rs"; then
  echo "orbit-config document/io must remain a std/orbit-common leaf"
  fail=1
fi
if dependency_matches -n '^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?use[[:space:]]' "$config_src/document/io.rs" |
  grep -vE '[[:space:]]use[[:space:]]+(std|orbit_common)::|:use[[:space:]]+(std|orbit_common)::'; then
  echo "orbit-config document/io must remain a std/orbit-common leaf"
  fail=1
fi

# [ORB-22417] Built-in crew defaults live in the crew_defaults leaf, below
# snapshot admission, resolved config, layering and seeding, so the registry
# admits the default crews without naming resolved config (the crate-root
# re-exports of resolved config count as the same edge). The leaf itself uses
# only std, orbit-common and orbit-types: no sibling module.
config_resolved_names='resolved|ResolvedConfig|PrSettings|CodexExecutionPolicy|ExecutionEnvPolicy|CompatibilityConfigKey|CompatibilityConfigKeyDisposition|RETIRED_SYSTEM_CREW|RETIRED_SYSTEM_CREW_WARNING|compatibility_config_keys_at|compatibility_config_keys_present|disabled_crew_message|executor_host_os|names_retired_system_crew'
if ! super_chains_into "$config_src" registry "$config_resolved_names" crate-root; then
  echo "orbit-config registry must not name resolved config; read crew defaults through crew_defaults"
  fail=1
fi
if dependency_matches -n '\b(crate|super|self|toml|toml_edit|serde|serde_json|jsonschema|tracing)::|^[[:space:]]*extern crate[[:space:]]' "$config_src/crew_defaults.rs"; then
  echo "orbit-config crew_defaults must remain a std/orbit-common/orbit-types leaf"
  fail=1
fi
if dependency_matches -n '^[[:space:]]*(pub(\([^)]*\))?[[:space:]]+)?use[[:space:]]' "$config_src/crew_defaults.rs" |
  grep -vE '[[:space:]]use[[:space:]]+(std|orbit_common|orbit_types)::|:use[[:space:]]+(std|orbit_common|orbit_types)::'; then
  echo "orbit-config crew_defaults must remain a std/orbit-common/orbit-types leaf"
  fail=1
fi

# [ORB-22005] Composition is the only joiner, so the adapter names neither
# bootstrap nor composition. Their operations are functions, reachable only by
# the paths this check refuses.
core_src="$repo_root/crates/orbit-core/src"
if ! super_chains_into "$core_src/adapter" "" 'bootstrap|composition' crate-root; then
  echo "orbit-core adapter must not name bootstrap or composition; reach them through an app-owned port [ORB-22005]"
  fail=1
fi

# Bootstrap sits below composition: it imports app, unit, migrate, runtime and
# lower workspace crates, never composition.
if ! super_chains_into "$core_src/bootstrap" "" 'composition' crate-root; then
  echo "orbit-core bootstrap must not name composition; receive ports such as StoreOpener from composition"
  fail=1
fi

# Units and migrations sit below the adapter and the joiners: they name none
# of them and reach them only through a port the lower module owns.
for layer in unit migrate; do
  if ! super_chains_into "$core_src/$layer" "" 'adapter|bootstrap|composition' crate-root; then
    echo "orbit-core ${layer} must not name adapter, bootstrap or composition; reach them through a port the ${layer} module owns"
    fail=1
  fi
done

# Runtime is the lowest core layer. It must not name a higher layer.
if ! super_chains_into "$core_src/runtime" "" 'adapter|bootstrap|composition|migrate|unit' crate-root ||
  ! super_chains_into "$core_src/runtime" "" 'crate::app::gc|crate::app::review|crate::app::automation|crate::app::run|crate::app::task' named-path; then
  echo "orbit-core runtime must not name higher layers, including app::run and app::task"
  fail=1
fi

# Every entry of `app/task` is a task flow, held to the lower-module rules
# below, except the app's surface: its `mod.rs`, the command dispatch and read
# models that may name higher apps, and its tests.
task_surface=' audit.rs decision_dispatch.rs lifecycle.rs listing.rs mod.rs operation.rs projection.rs publication.rs read.rs show.rs surface.rs tests web.rs why_stuck.rs write.rs '
if [[ ! -d "$core_src/app/task" ]]; then
  echo "dependency scan path missing: $core_src/app/task" >&2
  exit 1
fi
task_flows=()
for task_entry in "$core_src"/app/task/*; do
  [[ -e "$task_entry" ]] || continue
  [[ "$task_surface" == *" ${task_entry##*/} "* ]] && continue
  task_flows+=("app/task/${task_entry##*/}")
done

# [ORB-31629] The host and doctor apps name the browser kit through `orbit-exec`.
# `crate::bootstrap::browser_kit` is a `test-support` fixture alias, so a production
# path through it is the reversed `app -> bootstrap` edge. The host app's other
# `crate::bootstrap` and `crate::composition` imports stay outside this check; the
# doctor app's composition path is checked below [ORB-40290].
for kit_app in host doctor; do
  if [[ ! -d "$core_src/app/$kit_app" ]]; then
    echo "dependency scan path missing: $core_src/app/$kit_app" >&2
    exit 1
  fi
  if ! super_chains_into "$core_src/app" "$kit_app" 'crate::bootstrap::browser_kit' named-path; then
    echo "orbit-core app::${kit_app} must name the browser kit through orbit_exec, not crate::bootstrap::browser_kit"
    fail=1
  fi
done

# [ORB-40290] The doctor app receives its store opener through `app::doctor::Host`,
# which the composition tier implements. No production path in it names
# `crate::composition`; the `crate::Core` the app is allowed stays accepted.
if ! super_chains_into "$core_src/app" doctor 'crate::composition' named-path; then
  echo "orbit-core app::doctor must receive its store opener through app::doctor::Host, not crate::composition"
  fail=1
fi

# Skill owns discovery flows; bootstrap may call the skill app, never the reverse.
if ! super_chains_into "$core_src" "app/skill" 'crate::bootstrap' named-path; then
  echo "orbit-core app::skill must not depend on bootstrap"
  fail=1
fi

# These apps and units reach adapters or the joiners only through ports they
# own.
for moved_subject in app/gc app/review app/automation unit/landing unit/managed_asset unit/sweep_filing unit/backlog_forecast unit/workspace_auto unit/admission unit/distributed unit/crew_pool app/run "${task_flows[@]}"; do
  if ! super_chains_into "$core_src" "$moved_subject" 'crate::adapter|crate::bootstrap|crate::composition' named-path; then
    echo "orbit-core ${moved_subject//\//::} must reach adapters, bootstrap and composition through ports it owns"
    fail=1
  fi
done

# `app/update` no longer calls adapter, bootstrap or composition after its
# authority-ledger read moved into a unit, so it may name none of them. Its
# forbidden-upcall check stays apart from the moved-subject loop above, whose
# subjects must reach those modules through ports they own.
if ! super_chains_into "$core_src" app/update 'crate::adapter|crate::bootstrap|crate::composition' named-path; then
  echo "orbit-core app::update must not name adapter, bootstrap or composition"
  fail=1
fi

# [ORB-17924], [ORB-17943] `task` reaches the state scheduler and its bounded
# `Source` Git reader only through `task::TaskAutomationPort` and
# `task::SourceGit`, with no allowlist. The scheduler lives in
# `app::automation`, which implements the port on `TaskPort` bound in
# `app::port`; a path naming `app::automation` is the reintroduced edge
# [ORB-22035]. The task flow loop below checks it.

# [ORB-17936] `task` is the lowest of the ten modules above contracts. It
# reaches `job`, `app::review`, `unit::distributed`,
# `unit::sweep_filing` and `unit::workspace_auto` only through the ports it
# owns (`TaskJobPort`, `TaskReviewPort`, `TaskDistributedPort`,
# `TaskSweepFilingPort`, `TaskWorkspaceAutoPort`), which `app::run`,
# `app::review` and the units implement on their `TaskPort`
# bound in `app::port`. The lower-module guard below refuses any
# `app::review` path. Task never names `unit::distributed` or
# `unit::pull_drain`; the higher-unit path guard below rejects them. A
# path, a grouped tree or a `super::` chain that climbs out of `task` into one
# of them is a reintroduced edge [ORB-17972], [ORB-22003]. `tag_instruction`
# sits outside the module order but above `task`
# [ORB-22289]: task reads commit-pinned files through its own
# `task::base_revision`, never through it. `unit::backlog_forecast` is
# above `unit::workspace_auto` and task has no port to it [ORB-22287]; it is
# guarded with the other lower modules below. `app::codebase` sits above
# `task` [ORB-22625]: task owns the
# pure block classification (`task::classify_block`) and records a done
# landing's diff stats through `TaskCodebasePort`, which `app::codebase`
# implements on `TaskPort` and binds in `app::port`; `app::codebase` reads
# `distributed` itself.
# `app::resident` sits outside the order but above `task` [ORB-22955]: it drives
# task writes, so a decision answer applies a resident grant, and a task
# comment write admits a resident record and refuses one needing redaction,
# only through `TaskResidentPort`, implemented by `app::resident::TaskPort`
# and bound in `app::port`. `app::experiment` sits outside the order but above `task`
# [ORB-23015]: it reads tasks and their crew source back, so task show's
# assignment readout and the provider-limit gate's experiment-pool check go
# only through `TaskExperimentPort`, bound in `app::port`. `app::agent` reads
# task data for agent reporting, so task cannot call it directly.
# The moved job flows are functions in `app::run`;
# a `crate::app::run` path from task is the same upward edge. The task flow
# loop below checks each of these edges.

# [ORB-28427] `notice` and `search` live in `app/`, above `task`. `task`
# reaches `notice` only through `TaskNoticePort`, bound in `app/port.rs`, and
# must never name either app directly. Like `resident`, those apps must not
# import `adapter` or `bootstrap`.
for moved_app in notice search resident; do
  if [[ ! -d "$core_src/app/$moved_app" ]]; then
    echo "dependency scan path missing: $core_src/app/$moved_app" >&2
    exit 1
  fi
  if ! super_chains_into "$core_src/app" "$moved_app" 'crate::adapter|crate::bootstrap' named-path; then
    echo "orbit-core app::${moved_app} must not import adapter or bootstrap"
    fail=1
  fi
done

# [ORB-31663] `task`, `auto_task`, `workspace` and `attention` once reached up
# into the adapter for the tool host's task parsers and JSON projections, the
# hub registry executor and the shell attention wait. Those now live in `app/`
# (`app/task/{input,json}.rs`, `app/workspace/register/hub_registry.rs`,
# `app/attention/wait.rs`), so none of the four may import `adapter`.
# `exec`, the command chokepoint, owns the invocation settlement marker
# (`app/exec/audit/scope.rs`) and the audit role-label rule
# (`app/exec/audit/role.rs`); the adapter imports both downward, so `exec`
# may not import `adapter` either.
for adapter_free_app in task auto_task workspace attention exec; do
  if [[ ! -d "$core_src/app/$adapter_free_app" ]]; then
    echo "dependency scan path missing: $core_src/app/$adapter_free_app" >&2
    exit 1
  fi
  if ! super_chains_into "$core_src/app" "$adapter_free_app" 'crate::adapter' named-path; then
    echo "orbit-core app::${adapter_free_app} must not import adapter"
    fail=1
  fi
done

# Task flows keep the lower-module rules: none names a module above task,
# whether `tag_instructions`, `app::automation`, `app::run`, `app::agent`,
# `app::codebase`, `app::resident`, `app::notice` or `app::search`. The adjacent
# surface dispatch files may name higher apps.
task_flow_higher='crate::unit::tag_instruction|crate::app::automation|crate::app::run|crate::app::agent|crate::app::codebase|crate::app::resident|app::resident|crate::app::notice|crate::app::search|app::notice|app::search'
for task_flow in "${task_flows[@]}"; do
  if ! super_chains_into "$core_src" "$task_flow" "$task_flow_higher" named-path; then
    echo "orbit-core ${task_flow//\//::} must reach the apps above task through task's ports bound in app::port, and must not name tag_instructions"
    fail=1
  fi
done

# Final recovery's sibling modules form a DAG [STD-02 §R39]: the shared
# requeue count (`requeue_count`) and the unresumable-publication escalation
# (`publication`) are leaves; the mechanical planners (`mechanical`) read only
# them; `planning` calls the mechanical planners and the leaves; `apply` calls
# `planning`. A `super::` chain, path or grouped tree that names a module above
# or beside a unit is a reintroduced edge.
# Bash 3.2 (macOS /bin/bash) has no associative arrays, so each unit's forbidden
# peers come from a case table, as `allowed_internal_deps` does. An unknown unit
# returns nonzero, which `set -e` turns into a failed guard.
final_recovery_path='crate::app::task::final_recovery'
final_recovery_forbidden_peers() {
  case "$1" in
    requeue_count) echo "apply|planning|mechanical|publication" ;;
    publication) echo "apply|planning|mechanical|requeue_count" ;;
    mechanical) echo "apply|planning" ;;
    planning) echo "apply" ;;
    *) return 1 ;;
  esac
}
for unit in requeue_count publication mechanical planning; do
  forbidden=""
  peers="$(final_recovery_forbidden_peers "$unit")"
  for peer in ${peers//|/ }; do
    forbidden+="|${final_recovery_path}::${peer}"
  done
  if ! super_chains_into "$core_src" "app/task/final_recovery/${unit}.rs" "${forbidden#|}" named-path; then
    echo "orbit-core final_recovery ${unit} must depend only on lower sibling modules: requeue_count and publication < mechanical < planning < apply"
    fail=1
  fi
done

# The engine calls these files back while a run is recovering. That run is still
# live, so starting another from here would put two runs on one task.
# Every `submit_` name `app::run` exports starts a run, so read those from its
# exports; the other ways to start, resume or launch one are listed here.
# `claims` holds the host's own insertion. A glob import of either module, or of
# one above it, would bring those names in unseen.
recovery_host='adapter/engine_host/runtime_host'
run_starts='crate::*|crate::app::*|crate::app::run::*|crate::adapter::*|crate::adapter::engine_host::*'
run_starts+='|crate::adapter::engine_host::runtime_host::*'
run_starts+='|crate::adapter::engine_host::runtime_host::claims::*'
run_starts+='|crate::adapter::engine_host::runtime_host::claims::insert_job_run'
for name in \
  adopt_orphaned_deliveries auto_resume_forge_held_runs \
  auto_resume_upgrade_interrupted_runs execute_pipeline_run_worker \
  repair_out_of_run_pull_requests \
  replay_job_run replay_job_run_with_claim run_job_v2_from_yaml \
  run_standing_drain_keeper_tick spawn_claimed_leaf_worker start_task_pr_auto_fix \
  wake_parked_job_runs \
  $(grep -oE '\bsubmit_[a-z0-9_]+' "$core_src/app/run/mod.rs" | sort -u); do
  run_starts+="|crate::app::run::${name}"
done
for callback in \
  host/recovery activity_tools auto_task checkpoints crew invocation recovery recovery_evidence; do
  if ! super_chains_into "$core_src" "$recovery_host/$callback.rs" "$run_starts" named-path; then
    echo "orbit-core recovery callback $callback must not start a run"
    fail=1
  fi
done

# [ORB-17937] `job` reaches the distributed drain and pull settlement only
# through the ports it owns (`JobDrainPort`, `JobPullSettlementPort`), which
# `unit::distributed` and `unit::pull_drain` implement on adapters bound in
# `app::port`. The higher-unit path guard below checks both edges.

# [ORB-17938] `job` reaches review admission, state automation, backlog
# admission and the auto drain's concurrency mode and leaf settlement only
# through the ports it owns (`ReviewAdmissionHook`, `JobAutomationPort`,
# `JobAdmissionPort`, `JobAutoConcurrencyPort`, `JobDrainLeafPort`
# [ORB-23198]). `app::automation`, `app::review`, `unit::admission` and
# `unit::workspace_auto` implement theirs on adapters bound in `app::port`;
# the lower-module guard below refuses any `app::review` path. The job name
# and filing tags
# it shares with `review` and `sweep_filing` are contracts. A path, a grouped
# tree or a `super::` chain out of `job` into any of them is a reintroduced
# edge [ORB-22003]. Their functions are reachable only by the paths these
# checks refuse. `app::experiment` sits above
# `job` [ORB-23015]: crew admission, fresh claim routing, claimed-leaf crew
# installation and claimed-leaf capture validation reach it through
# `CrewPoolExperimentPort` and `JobExperimentPort`, and the pool they read is the
# `contracts::ExperimentCrewPool` value.
for job_consumer in unit/crew_pool app/run; do
  if ! super_chains_into "$core_src" "$job_consumer" 'crate::app::automation' named-path; then
    echo "orbit-core ${job_consumer//\//::} must reach review and automation through job ports"
    fail=1
  fi
done

# Lower modules reach `app::review` only through the ports they
# own (`TaskReviewPort`, `ReviewAdmissionHook`, `AutomationReviewPort`), which
# `app::review` implements on adapters bound in app::port.
for lower_module in "${task_flows[@]}" unit/crew_pool app/run; do
  if ! super_chains_into "$core_src" "$lower_module" 'crate::app::review' named-path; then
    echo "orbit-core ${lower_module//\//::} must not name app::review; use lower-owned ports bound in app::port"
    fail=1
  fi
done
if ! super_chains_into "$core_src" app/automation 'crate::app::review' named-path; then
  echo "orbit-core app::automation must not name app::review; use lower-owned ports bound in app::port"
  fail=1
fi

# [ORB-17939] Above `job`, each module names only the modules below it in
# `automation < review < distributed < unit::pull_drain < unit::admission <
# unit::workspace_auto < unit::backlog_forecast < unit::sweep_filing`. The cut
# edges go through ports the lower module owns: `automation::AutomationReviewPort`
# (before-PR coverage and the reviewer pools, implemented by `review`),
# `review::ReviewDistributedPort`
# (the owner's ship contract and machine) and `distributed::
# DistributedAdmissionPort` (the executor census); automation's pilot
# reservations and review's handoff console take the owner's commit boundary
# and completion authority through `job::JobDrainPort`, and admission's
# backlog listing takes the live leaves' tasks through
# `task::TaskWorkspaceAutoPort`. The distributed mutation gate is a contract.
# A path, a grouped tree, a `super::` chain into a higher module, or a call
# to the functions those ports wrap is a reintroduced edge.

# Fail when production code under module `$1` calls one of the `|`-separated
# functions `$2` those ports wrap.
guard_upper_layer() {
  local module="$1" calls="$2"
  if dependency_matches -n "\\b(${calls})\\s*(::<[^>]*>)?\\s*\\(" \
    "$core_src/$module" -g '*.rs' -g '!**/tests/**'; then
    echo "orbit-core ${module} must reach unit::distributed only through ports the lower module owns"
    fail=1
  fi
}
guard_upper_layer app/automation \
  'configured_pool_members|review_pool_by_os|select_review_crew|review_crew_candidates|admission_claims'
guard_upper_layer app/review \
  'admission_claims|owner_completion_authority|owner_ship_contract|distributed_owner_machine_id'

# The moved pull drain still reaches the adapter through PullTransportPort and
# takes its runtime from its caller.
if ! super_chains_into "$core_src" unit/pull_drain 'crate::adapter|crate::bootstrap|crate::composition' named-path; then
  echo "orbit-core unit::pull_drain must not name adapter, bootstrap or composition"
  fail=1
fi

# The moved distributed drain reaches the higher units only through the ports
# it owns, which they implement on adapters bound in app::port.
if ! super_chains_into "$core_src" unit/distributed 'crate::unit::pull_drain|crate::unit::admission|crate::unit::workspace_auto|crate::unit::backlog_forecast|crate::unit::sweep_filing' named-path; then
  echo "orbit-core unit::distributed must reach higher units through ports the lower module owns"
  fail=1
fi

# Only the lower-owned ports reach the higher units from the lower modules.
# The drain, pull settlement and admission adapters are bound in app::port.
# Existing run commands query or dispatch the higher drain units directly.
# The app root also re-exports the distributed command types for surfaces.
run_drain_commands='app/run/dashboard.rs|app/run/dashboard_drain.rs|app/run/drain.rs|app/run/inspection.rs|app/run/mod.rs|app/run/read.rs|app/run/show.rs|app/run/submit/submission.rs'
for lower_module in "${task_flows[@]}" unit/crew_pool app/run; do
  if ! super_chains_into "$core_src" "$lower_module" 'crate::unit::distributed|crate::unit::pull_drain|crate::unit::admission|crate::unit::workspace_auto|crate::unit::backlog_forecast|crate::unit::sweep_filing' named-path '' "$run_drain_commands"; then
    echo "orbit-core ${lower_module//\//::} must reach higher units through ports the lower module owns"
    fail=1
  fi
done

# Crew pools are below job; all higher services enter through pool-owned ports.
if ! super_chains_into "$core_src" unit/crew_pool 'crate::app::run' named-path; then
  echo "orbit-core unit::crew_pool must not import app::run"
  fail=1
fi

# Crew pools sit between task and run. Task still reaches crew selection
# through TaskJobPort, whose job adapter delegates to unit::crew_pool.
for lower_module in "${task_flows[@]}"; do
  if ! super_chains_into "$core_src" "$lower_module" 'crate::unit::crew_pool' named-path; then
    echo "orbit-core ${lower_module//\//::} must not name unit::crew_pool; task uses TaskJobPort"
    fail=1
  fi
done

if ! super_chains_into "$core_src" app/automation 'crate::unit::distributed|crate::unit::pull_drain|crate::unit::admission|crate::unit::workspace_auto|crate::unit::backlog_forecast|crate::unit::sweep_filing' named-path; then
  echo "orbit-core app::automation must reach higher units through ports the lower module owns"
  fail=1
fi

if ! super_chains_into "$core_src" app/review 'crate::unit::distributed|crate::unit::pull_drain|crate::unit::admission|crate::unit::workspace_auto|crate::unit::backlog_forecast|crate::unit::sweep_filing' named-path; then
  echo "orbit-core app::review must reach higher units through ports the lower module owns"
  fail=1
fi

if ! super_chains_into "$core_src" unit/pull_drain 'crate::unit::admission|crate::unit::workspace_auto|crate::unit::backlog_forecast' named-path; then
  echo "orbit-core unit::pull_drain must reach higher units through ports the lower module owns"
  fail=1
fi

if ! super_chains_into "$core_src" unit/admission 'crate::unit::workspace_auto|crate::unit::backlog_forecast' named-path; then
  echo "orbit-core unit::admission must not name unit::workspace_auto or unit::backlog_forecast"
  fail=1
fi

# [ORB-22287] The forecast calls workspace_auto. Both call admission.
if ! super_chains_into "$core_src" unit/workspace_auto 'crate::unit::backlog_forecast' named-path; then
  echo "orbit-core unit::workspace_auto must not name unit::backlog_forecast"
  fail=1
fi

# Lower units must not reach sweep_filing.
for moved_lower in unit/pull_drain unit/admission unit/workspace_auto unit/backlog_forecast; do
  if ! super_chains_into "$core_src" "$moved_lower" 'crate::unit::sweep_filing' named-path; then
    echo "orbit-core ${moved_lower/\//::} must not name unit::sweep_filing"
    fail=1
  fi
done

# [ORB-23334] `app::auto_task` sits above `automation`: its scheduler
# evaluates delivery and conditions through automation, its listing projection
# reads automation inspection and its enable path uses automation's preview.
# Automation reads the catalog, validated definitions, discovery paths,
# accepted history, open-instance dedupe and template/mint parameters only
# through `automation::AutomationAutoTaskPort`, implemented on
# `app::auto_task::AutomationPort` and bound in `app::port`. Job admission and
# pull admission reach the auto-task job-step rules only through
# `job::JobAutoTaskPort` and `distributed::DistributedAutoTaskPort`, bound the
# same way. A path or a grouped tree naming `app::auto_task`, however it is
# reached, is a reintroduced edge. The downward edges from `app::auto_task`
# stay legal.
auto_task_path='crate::app::auto_task'
for job_consumer in unit/crew_pool app/run; do
  if ! super_chains_into "$core_src" "$job_consumer" "$auto_task_path" named-path; then
    echo "orbit-core ${job_consumer//\//::} must reach app::auto_task through the job auto-task port bound in app::port"
    fail=1
  fi
done
if ! super_chains_into "$core_src" app/automation "$auto_task_path" named-path; then
  echo "orbit-core app::automation must reach app::auto_task through its auto-task port bound in app::port"
  fail=1
fi
if ! super_chains_into "$core_src" unit/distributed "$auto_task_path" named-path; then
  echo "orbit-core unit::distributed must reach app::auto_task through its auto-task port bound in app::port"
  fail=1
fi
# app::experiment reads tasks, runs, claim receipts, tag instructions and agent
# facts. Lower modules that need experiment operations use their own ports
# bound in app::port. Agent facts have no dependency on experiment.
if ! super_chains_into "$core_src/app" experiment 'crate::adapter|crate::bootstrap|crate::composition' named-path; then
  echo "orbit-core app::experiment must not name adapter, bootstrap or composition"
  fail=1
fi

experiment_path='crate::app::experiment'
for experiment_consumer in "${task_flows[@]}" unit/tag_instruction.rs unit/crew_pool unit/distributed app/run; do
  if ! super_chains_into "$core_src" "$experiment_consumer" "$experiment_path" named-path '' app/run/dashboard.rs; then
    echo "orbit-core ${experiment_consumer%.rs} must reach app::experiment through its experiment port bound in app::port"
    fail=1
  fi
done
if ! super_chains_into "$core_src/app" agent "$experiment_path" named-path; then
  echo "orbit-core app::agent must not name app::experiment"
  fail=1
fi
if ! super_chains_into "$core_src/runtime" "" "$experiment_path" named-path; then
  echo "orbit-core runtime must not name app::experiment"
  fail=1
fi

# [ORB-22708] Landing sits above distributed. Task owns the pure
# handoff-to-claim read. Review reaches dispatch through its own
# ReviewLandingDispatchPort, bound in app::port. The review app's dashboard
# flow (`app/review/dashboard.rs`) is the owner's governed retry action, which
# has called `unit::landing` from the app entry since before review moved into
# `app::review`; every other review path is checked.
review_landing_scan=()
for review_entry in "$core_src"/app/review/*; do
  [[ -e "$review_entry" && "${review_entry##*/}" != dashboard.rs ]] || continue
  review_landing_scan+=("app/review/${review_entry##*/}")
done
for lower_module in "${task_flows[@]}" unit/crew_pool app/run ${review_landing_scan[@]+"${review_landing_scan[@]}"}; do
  if ! super_chains_into "$core_src" "$lower_module" 'crate::unit::landing' named-path; then
    echo "orbit-core ${lower_module} must not name unit::landing; task owns handoff claim resolution, and review dispatches through review::ReviewLandingDispatchPort"
    fail=1
  fi
done
if ! super_chains_into "$core_src" unit/distributed 'crate::unit::landing' named-path; then
  echo "orbit-core unit::distributed must not name unit::landing; task owns handoff claim resolution, and review dispatches through review::ReviewLandingDispatchPort"
  fail=1
fi

# The routine app sits above automation and app::auto_task, and consumes clock
# and schedule display contracts without a back-edge. The resident app reads
# the selected-checkout cycle switch through its own status port.
# Match the crate-qualified path so relative imports are checked at their
# lexical depth, where `app::routine` can name a different module.
if [[ ! -d "$core_src/app/routine" ]]; then
  echo "dependency scan path missing: $core_src/app/routine" >&2
  fail=1
fi
if ! super_chains_into "$core_src/app" automation 'crate::app::routine' named-path; then
  echo "orbit-core app::automation must not name app::routine; use lower-owned contracts"
  fail=1
fi
if ! super_chains_into "$core_src/app" auto_task 'crate::app::routine' named-path; then
  echo "orbit-core app::auto_task must not name app::routine; use lower-owned contracts"
  fail=1
fi
if ! super_chains_into "$core_src/app" resident 'crate::app::routine' named-path; then
  echo "orbit-core app::resident must not name app::routine; use resident::ResidentRoutineStatusPort"
  fail=1
fi

# [ORB-31022] The declared order (docs/architecture/orbit-core.md, App order)
# places every app, frame module and unit, lowest first. It is a plain import
# rule: production code under one names no app or unit above it, and a leaf
# app names no app. An operation is a function in its owner's module, so a
# call into a higher module carries a path this rule reads. The table also
# lists the apps each app and frame module names: production code names only
# those, and a row lists none it no longer names. A missing page, section or
# app directory fails closed. The targeted prohibitions above still apply.
for app_order_check in check-order check-names; do
  app_order_status=0
  app_order_output="$(python3 "$repo_root/scripts/architecture/app_order.py" "$app_order_check" --root "$repo_root")" ||
    app_order_status=$?
  if [[ "$app_order_status" -ne 0 ]]; then
    printf '%s\n' "${app_order_output:-app order: $app_order_check exited $app_order_status}"
    fail=1
  fi
done

# Selective-review retirement removed review's risk-model freeze and its
# codebase dependency. Keep that direction closed: review has no
# `app::codebase` exception, and reads candidate size only through
# `ReviewCandidateSizePort`, which `app::codebase` implements on `ReviewPort`
# and binds in `app::port`.
if ! super_chains_into "$core_src" app/review 'crate::app::codebase' named-path; then
  echo "orbit-core review must not name app::codebase; read candidate size through review::ReviewCandidateSizePort bound in app::port"
  fail=1
fi

# [ORB-22287] `app::codebase` sits outside the order. The forecast's one
# authorized edge into it is `use crate::app::codebase::task_riskiness_model;`
# and its sole call `let risk_model = task_riskiness_model(runtime)?;` in
# `assembly.rs`, whose returned model answers `forecast_regression_prior`.
# Any other path into `app::codebase` (an inline path, a grouped tree, an
# alias, a re-export or a `super::` chain), any second use in `assembly.rs`, or
# any path from `app::codebase` back into the forecast, is a new edge.
forecast_codebase_allowed='/backlog_forecast/assembly\.rs:[0-9]+:use crate::app::codebase::task_riskiness_model;$'
forecast_codebase_paths="$(super_chains_into "$core_src" unit/backlog_forecast 'crate::app::codebase' named-path)" ||
  forecast_codebase_status=$?
forecast_codebase_unallowed="$(printf '%s\n' "$forecast_codebase_paths" | rg -v -- "$forecast_codebase_allowed" | rg -v '^$' || true)"
# A match prints its line; a nonzero exit with nothing printed is a scan error.
if { [[ "${forecast_codebase_status:-0}" -ne 0 ]] && [[ -z "$forecast_codebase_paths" ]]; } ||
  [[ -n "$forecast_codebase_unallowed" ]]; then
  [[ -n "$forecast_codebase_unallowed" ]] && printf '%s\n' "$forecast_codebase_unallowed"
  echo "orbit-core backlog_forecast may reach app::codebase only through use crate::app::codebase::task_riskiness_model; in assembly.rs"
  fail=1
fi
if ! worker_call forecast_codebase_uses "$core_src"; then
  echo "orbit-core backlog_forecast must use task_riskiness_model only as the single authorized import and call in assembly.rs"
  fail=1
fi
if [[ ! -d "$core_src/app/codebase" ]]; then
  echo "dependency scan path missing: $core_src/app/codebase" >&2
  exit 1
fi
if dependency_matches -n 'crate::unit::backlog_forecast\b' \
  "$core_src/app/codebase" -g '*.rs' -g '!**/tests/**' ||
  dependency_matches -n -U 'crate::unit::\{[^}]*\bbacklog_forecast\b' \
    "$core_src/app/codebase" -g '*.rs' -g '!**/tests/**' ||
  ! super_chains_into "$core_src/app" codebase 'crate::unit::backlog_forecast' named-path; then
  echo "orbit-core app::codebase must not name unit::backlog_forecast"
  fail=1
fi

if dependency_matches -n 'ResolvedConfig::load|ConfigRoots::' \
  "$repo_root/crates/orbit-runtime/src" \
  -g '*.rs' -g '!**/tests/**'; then
  echo "orbit-runtime must consume resolved config supplied by composition"
  fail=1
fi

# orbit-store is intentionally one crate, but its internal persistence graph
# is directional: contract is a leaf; each driver is
# isolated; task writes across drivers belong to the commit boundary; the claim
# rules sit above the boundary, the task store above both, and repositories
# below all three.
store_src="$repo_root/crates/orbit-store/src"
# The claim unit's crate-root re-exports (`pub use claim::{…}` in lib.rs) are the
# same edge as `crate::claim`, in every layer below the claim rules [ORB-33166].
store_claim_names='crate::claim|crate::AdmissionCall|crate::TaskCoordination|crate::admission_refusal'
# [ORB-33053] lib.rs also re-exports the task store and the commit boundary at
# the crate root, so each ban names the root spelling as well as the owning
# module.
store_task_names='crate::task|crate::TaskV2Store|crate::CoordinatedWorkspaceBackends|crate::TaskArtifactRepository|crate::TaskDocumentRepository|crate::TaskHistoryRepository|crate::TaskReservationRepository|crate::WorkspaceTaskBackends'
store_boundary_names='crate::boundary|crate::TaskCommitBoundary'
# [ORB-39287] The store and file_store facades sit at the repository tier,
# above contract and both drivers. Each owning module and its crate-root
# re-exports are the same upward edge from those lower layers.
store_facade_names='crate::store|crate::Snapshot|crate::Tx|crate::file_store|crate::FileStore|crate::FileSnapshot|crate::FileTx|crate::AutoTaskStore'
# Claim snapshots and the commit boundary / task store use Store::read, so the
# lower Store facade must not point back to claim-, boundary- or task-owned
# types through either the module or its crate-root exports, nor to migrations.
# The file facade sits in the same tier as Store and the repositories it hands
# out, so it may import them but not claim-, boundary-, task- or migrate-owned
# names.
if ! super_chains_into "$store_src" store.rs "${store_boundary_names}|${store_claim_names}|${store_task_names}|crate::migrate" named-path; then
  echo "orbit-store Store facade must not name claim rules, the task store, the task boundary or migrations"
  fail=1
fi

if ! super_chains_into "$store_src" file_store.rs "${store_boundary_names}|${store_claim_names}|${store_task_names}|crate::migrate" named-path; then
  echo "orbit-store FileStore facade must not name claim rules, the task store, the task boundary or migrations"
  fail=1
fi

# [ORB-33084] Contract, both drivers and the repositories sit below the claim
# rules, so none of them may name `crate::claim` or its crate-root exports.
if ! super_chains_into "$store_src" contract "crate::driver|crate::repository|crate::migrate|${store_boundary_names}|${store_claim_names}|${store_task_names}|${store_facade_names}|crate::Store|crate::StoreTx" named-path ||
  dependency_matches -n '\brusqlite\b' \
    "$store_src/contract" -g '*.rs' -g '!**/tests/**'; then
  echo "orbit-store contract must not import persistence implementations, the store facades, the task store or the task boundary"
  fail=1
fi

if ! super_chains_into "$store_src" driver/file "crate::driver::sqlite|crate::repository|crate::migrate|${store_boundary_names}|${store_claim_names}|${store_task_names}|${store_facade_names}|crate::Store|crate::StoreTx" named-path; then
  echo "orbit-store file driver must not import SQLite, repositories, migrations, the store facades, the task store or the task boundary"
  fail=1
fi

# Store and StoreTx are defined in driver/sqlite itself, so unlike contract
# and driver/file it keeps naming them; the facades above still stay banned.
if ! super_chains_into "$store_src" driver/sqlite "crate::driver::file|crate::repository|crate::migrate|${store_boundary_names}|${store_claim_names}|${store_task_names}|${store_facade_names}" named-path; then
  echo "orbit-store SQLite driver must not import file drivers, repositories, migrations, the store facades, the task store or the task boundary"
  fail=1
fi

if ! super_chains_into "$store_src" repository "${store_boundary_names}|${store_claim_names}|${store_task_names}|crate::migrate" named-path include-tests; then
  echo "orbit-store repository must not import the task boundary, claim rules, the task store or migrations"
  fail=1
fi

if ! super_chains_into "$store_src" boundary "${store_claim_names}|${store_task_names}|crate::migrate" named-path include-tests; then
  echo "orbit-store boundary must not import claim rules, the task store or migrations"
  fail=1
fi

if ! super_chains_into "$store_src" claim "${store_task_names}|crate::migrate" named-path include-tests; then
  echo "orbit-store claim rules must not import the task store or migrations"
  fail=1
fi

# [ORB-39287] The task store sits below migrations; its test trees are
# excluded like contract's and the drivers'.
if ! super_chains_into "$store_src" task "crate::migrate" named-path; then
  echo "orbit-store task store must not import migrations"
  fail=1
fi

if ! super_chains_into "$store_src" repository/task_bundle "${store_boundary_names}|crate::migrate|crate::claim" named-path include-tests; then
  echo "orbit-store task bundle repository must not import the task boundary or migrations"
  fail=1
fi

for retired_path in \
  "$store_src/boundary/journal" \
  "$store_src/boundary/v2_bundle.rs" \
  "$store_src/boundary/import.rs" \
  "$store_src/boundary/restore.rs" \
  "$store_src/boundary/reindex.rs" \
  "$store_src/boundary/v2" \
  "$store_src/boundary/operations.rs" \
  "$store_src/boundary/coordination" \
  "$store_src/backend" \
  "$store_src/contracts" \
  "$store_src/compose" \
  "$store_src/file" \
  "$store_src/fs" \
  "$store_src/sqlite" \
  "$store_src/state_io" \
  "$store_src/task_migration" \
  "$store_src/workflow"; do
  if [[ -e "$retired_path" ]]; then
    echo "retired orbit-store ownership path still exists: $retired_path"
    fail=1
  fi
done

# A `schema/` directory holds only schema: `mod.rs` is the ordered step list
# and defines no function, struct or enum. The code that opens a database, runs
# or reads its ledger or reports compatibility sits in the driver directory
# beside `schema/`.
for schema_mod in "$store_src"/driver/sqlite/*/schema/mod.rs; do
  [[ -f "$schema_mod" ]] || continue
  if grep -nE '^(pub(\([^)]*\))? )?(const )?(fn|struct|enum) ' "$schema_mod"; then
    echo "orbit-store schema/mod.rs must define no fn, struct or enum; move it beside schema/: $schema_mod"
    fail=1
  fi
done

for retired_path in \
  "$repo_root/crates/orbit-core/src/command" \
  "$core_src/application" \
  "$repo_root/crates/orbit-runtime/src/orbit_tool_host" \
  "$repo_root/crates/orbit-runtime/src/engine/runtime_host.rs"; do
  if [[ -e "$retired_path" ]]; then
    echo "retired runtime ownership path still exists: $retired_path"
    fail=1
  fi
done

# State consumers share Automation's evaluator and Store checkpoint owner.
# Core may gather authoritative facts, but must not grow a second checkpoint
# implementation or hashing/coverage acceptance path [ORB-11331].
if dependency_matches -n 'automation_commit\(|Sha256' \
  "$core_src/app/automation" \
  --glob '*.rs' --glob '!**/tests/**'; then
  echo "Core automation must use the shared scheduling/checkpoint contract"
  fail=1
fi

# Before-PR review [ORB-11333] composes authority and Git evidence in Core and
# persists through Store; the coverage acceptance and exclusion rules, task
# meaning digests, and landing classification stay in Automation's `review`
# module. Core's review module must not grow its own digest, validator,
# checkpoint, or evaluator.
if dependency_matches -n 'automation_commit\(|Sha256|fn evaluate\b|fn exclusion\b|fn certificate_acceptable\b|fn task_meaning_digest\b|definition_epoch' \
  "$core_src/app/review" \
  --glob '*.rs' --glob '!**/tests/**'; then
  echo "Core review must use orbit-automation's shared coverage rules and Store persistence"
  fail=1
fi

if dependency_matches -n '\.review\(\)|ReviewRepository' \
  "$repo_root/crates/orbit-automation/src" \
  --glob '*.rs' --glob '!**/tests/**'; then
  echo "orbit-automation must not persist review evidence; Store owns ledgers and certificates"
  fail=1
fi

# [ORB-24097] `vcs::commit::convention` is the lower owner of the shared task
# projections; it must not name `pr` or `delivery`, and the named commit/handoff
# consumers must read the projections from conventions, not PR rendering.
# Unrelated PR operations in those consumers stay legal.
vcs_src="$repo_root/crates/orbit-engine/src/executor/automation/vcs"
if dependency_matches -n '\bpr\b' "$vcs_src/commit/convention.rs" ||
  ! super_chains_into "$vcs_src" commit/convention.rs 'delivery' named-path; then
  echo "orbit-engine vcs conventions must not reference pr or delivery; it owns the shared task projections"
  fail=1
fi
projection_names='meaningful_execution_summary|render_acceptance_criteria|task_url|is_placeholder_execution_summary'
for consumer in commit/handoff.rs candidate/commit_action.rs commit/summary.rs commit/already/resolved.rs; do
  if dependency_matches -n "\b(pr|delivery|body)::(${projection_names})\b|\b(pr|delivery)::\*|\b(pr|delivery)::body::\b" "$vcs_src/$consumer" ||
    dependency_matches -n -U "\b(pr|delivery)::\{[^}]*\b(${projection_names})\b" "$vcs_src/$consumer" ||
    dependency_matches -n -U "\b(pr|delivery)::body::\{[^}]*\b(${projection_names})\b" "$vcs_src/$consumer"; then
    echo "orbit-engine vcs ${consumer} must read task projections from conventions, not pr or delivery"
    fail=1
  fi
done

vcs_path='crate::executor::automation::vcs'
# Shared hosted-check handling sits below landing. Scan Rust identifiers and
# use trees so the word landing in unchanged evidence and docs is not an edge.
# Delivery and claim must consume checks directly, never through landing.
if ! super_chains_into "$vcs_src" checks "$vcs_path::delivery::landing|delivery::landing" named-path; then
  echo "orbit-engine vcs checks must not reference landing"
  fail=1
fi
for consumer in delivery candidate/claim; do
  if ! super_chains_into "$vcs_src" "$consumer" "$vcs_path::delivery::landing::checks|delivery::landing::checks" named-path; then
    echo "orbit-engine vcs ${consumer} must consume checks directly, not delivery::landing::checks"
    fail=1
  fi
done

# Print every forbidden Rust path segment as `<file>:<line>:<text>` and exit nonzero when one
# is found. A missing scan root fails closed. An optional fourth argument
# forbids a type name even in an unqualified use.
module_paths_into() {
  worker_call module_paths_into "$1" "$2" "$3" "${4:-}"
}

# [ORB-25311] Keep the existing path-segment bans on higher workflows, even
# through re-exports.
if ! module_paths_into "$vcs_src" pr 'delivery|checks|base|push|claim|candidate'; then
  echo "orbit-engine vcs pr must not name higher delivery workflows"
  fail=1
fi
# One row per consumer of the "Allowed dependencies" table in
# docs/design/vcs-domain/2_design.md: the subject, then what it may use.
# Discover both file and directory siblings so new subjects are denied by
# default. Resolve paths from the VCS root to allow worktree::cleanup and
# orbit_types::workflow::handoff even when a sibling shares their name.
# A name the VCS root or the crate root re-exports counts as its owner's.
check_vcs_siblings() {
  local subject="$1" allowed="$2" sibling name reexported forbidden="$vcs_path::*|vcs::*"
  reexported="$(worker_call vcs_reexport_paths "$repo_root/crates/orbit-engine/src" "$subject" "$allowed")"
  if [[ -n "$reexported" ]]; then
    forbidden+="|$reexported"
  fi
  # lib.rs also exposes these subjects at the crate root.
  for name in git pr review_gate validation; do
    if [[ "$name" != "$subject" && " $allowed " != *" $name "* ]]; then
      forbidden+="|crate::$name"
    fi
  done
  for sibling in "$vcs_src"/*; do
    name="${sibling##*/}"
    if [[ -f "$sibling" && "$name" == *.rs ]]; then
      name="${name%.rs}"
    elif [[ ! -d "$sibling" ]]; then
      continue
    fi
    case "$name" in
      mod|tests|"$subject") continue ;;
    esac
    if [[ " $allowed " == *" $name "* ]]; then
      continue
    fi
    forbidden+="|$vcs_path::$name|vcs::$name"
  done
  if ! super_chains_into "$vcs_src" "$subject" "$forbidden" named-path; then
    echo "orbit-engine vcs $subject may depend only on ${allowed:-nothing} among VCS siblings"
    fail=1
  fi
}
check_vcs_siblings git ''
check_vcs_siblings operations git
check_vcs_siblings worktree git
check_vcs_siblings commit git
check_vcs_siblings validation git
check_vcs_siblings pr operations
check_vcs_siblings checks 'git operations pr validation'
check_vcs_siblings candidate 'git operations pr worktree validation commit checks'
check_vcs_siblings review 'candidate validation pr'
# Delivery decides what lands. It asks worktree or candidate for a Git fact and
# candidate for a validated revision, so neither tool is its own to run.
check_vcs_siblings delivery 'candidate review pr worktree commit checks operations'

# [ORB-39853] Review takes observations. Even the allowed siblings expose
# effect ports, so exclude those and the compatibility entry points too.
review_effects='crate::context|crate::sandbox_spawn|crate::executor::automation::review|crate::normalize_review_decision'
review_effects+='|HostEnvironment|RuntimeHost|RunLifecycle|ReviewGate|VcsEnvironment|Dispatch|Reader|Writer|Publisher|Merger|ReadView|CommandPort|EvidencePort'
review_effects+='|std::fs|std::process|std::net|std::time|tokio|chrono|orbit_exec|orbit_store|reqwest|Fn|FnMut|FnOnce'
review_effects+='|pr::*|candidate::*|validation::*|HostReader|Command|Validation|HostEvidence|Retention|push_batch_changes|read_pr_status|run_host_sandbox_test|landing_wait_gate_cleared'
review_effects+='|run_private_vcs_operation|run_deferral_probe|run_review_skip_guard|review_skip_decision|judge_light_delivery|judge_light_delivery_with_key'
if ! super_chains_into "$vcs_src" review "$review_effects" named-path; then
  echo "orbit-engine vcs review must decide from immutable evidence without effect ports"
  fail=1
fi

# [ORB-25493] The PR model sits below candidate resume and delivery. Claim
# also has its own local delivery module, so resolve its other paths by root.
for consumer in checks candidate/publication.rs candidate/claim/published.rs candidate/resume; do
  if ! module_paths_into "$vcs_src" "$consumer" delivery; then
    echo "orbit-engine vcs ${consumer} must not name delivery; read the PR model from pr"
    fail=1
  fi
done
# Candidate may observe the PR and perform a scoped publication. Its row above
# denies delivery and review. These crate re-exports of them stay denied by
# name, wherever they are defined.
if ! super_chains_into "$vcs_src" candidate 'crate::review_gate|crate::landing_wait_gate_cleared|review_skip_decision|run_review_skip_guard' named-path; then
  echo "orbit-engine vcs candidate must not depend on delivery, landing or review"
  fail=1
fi

# Keep the shared check dependencies directed toward lower modules. The
# matching order is documented in docs/architecture/orbit-engine.md.
check_module_order() {
  local root="$1" prefix="$2" higher="$3" tier unit peer forbidden
  shift 3
  for tier in "$@"; do
    for unit in $tier; do
      if [[ -f "$root/$unit.rs" && ! -s "$root/$unit.rs" ]]; then
        continue
      fi
      forbidden="$higher"
      for peer in $tier; do
        if [[ "$peer" != "$unit" ]]; then
          forbidden+="|${prefix}::${peer}"
        fi
      done
      if [[ -n "$forbidden" ]] &&
        ! super_chains_into "$root" "$unit" "${forbidden#|}" named-path; then
        echo "orbit-engine ${root##*/} ${unit} must depend only on lower modules"
        fail=1
      fi
    done
    for unit in $tier; do
      higher+="|${prefix}::${unit}"
    done
  done
}

# Only validation coordinates the three layers. Retention does not call
# commands and commands never consult a baseline.
validation_layers=(baseline command evidence)
validation_facade="$(worker_call validation_facade_paths "$vcs_src/validation/mod.rs" \
  "$vcs_path::validation" "${validation_layers[@]}")"
check_module_order "$vcs_src/validation" "$vcs_path::validation" "$validation_facade" \
  "${validation_layers[@]}"

checks_path='crate::executor::automation::vcs::checks'
check_module_order "$vcs_src/checks" "$checks_path" '' \
  'recovery' 'head inherited rerun review_watch' \
  'annotations base_tip classify dependency_excerpt rerun_diagnostic' \
  'log suspect failure_ledger' 'jobs' \
  'base_update changed_path failure history log_cache read_wait rerun_request'
check_module_order "$vcs_src/checks/rerun" "$checks_path::rerun" '' \
  'classification plan' 'unreadable_log' 'send' 'conclusion step'
check_module_order "$vcs_src/checks/recovery" "$checks_path::recovery" '' \
  'act' 'classify' 'dependency state'

# The RuntimeHost port owns its dispatch contracts below activity execution.
# Include test-support and test fixtures; paths into orbit-types' workflow
# modules remain legal. The contract leaf must name no engine module at all.
engine_src="$repo_root/crates/orbit-engine/src"
if [[ ! -d "$engine_src/context" ]]; then
  echo "dependency scan path missing: $engine_src/context" >&2
  exit 1
fi
if ! super_chains_into "$engine_src" context activity_job crate-root include-tests; then
  echo "orbit-engine context must not name activity_job; RuntimeHost owns its dispatch contracts"
  fail=1
fi
if ! module_paths_into "$engine_src/context" dispatch_contract.rs crate; then
  echo "orbit-engine dispatch contracts must not name any crate:: module"
  fail=1
fi

# [ORB-26097] orbit-engine: `sandbox_spawn` sits below both
# `executor/automation` and `activity_job`, and `executor/automation` sits below
# `activity_job`. `sandbox_spawn.rs` may name `crate::context` (for
# `ResolvedSandbox`) and no other crate-root module or crate-root re-export.
# `executor/automation` must not name `activity_job` or any crate-root re-export
# of an `activity_job` item. Children of `activity_job` must read
# `DECLARED_FAILURE_EVIDENCE_KEY` from `context::dispatch_contract`, not the
# `activity_job` root.
if [[ ! -d "$engine_src/executor/automation" ]]; then
  echo "dependency scan path missing: $engine_src/executor/automation" >&2
  exit 1
fi
if [[ ! -f "$engine_src/sandbox_spawn.rs" ]]; then
  echo "dependency scan path missing: $engine_src/sandbox_spawn.rs" >&2
  exit 1
fi
for child in cli_runner job_executor; do
  if [[ ! -d "$engine_src/activity_job/$child" ]]; then
    echo "dependency scan path missing: $engine_src/activity_job/$child" >&2
    exit 1
  fi
done
engine_activity_job_names='activity_job|DispatchError|DispatchInvocationTrace|DispatchOutcome|JobOutcome|LinuxRuntimeWriteAuthority|ResolvedCliExecutor|ResolvedSandbox|ResolvedShellExecutor|SandboxMask|V2AuditWriter|V2DispatchInput|V2SqliteSink|dispatch_error_to_orbit|dispatch_v2_activity|execute_job_with_resume|load_activity_asset|resolve_crew_settings|resolve_job_catalog_refs_for_execution|resolve_job_catalog_refs_with_scripts_for_execution|validate_job|validate_job_deterministic_actions'
if ! super_chains_into "$engine_src" executor/automation "$engine_activity_job_names" crate-root; then
  echo "orbit-engine executor/automation must not name activity_job or its crate-root re-exports"
  fail=1
fi
engine_spawn_forbidden="$engine_activity_job_names|test_support|ci_log_signature|ci_run_event|execute_deterministic_action|normalize_review_decision|observe_accepted_published_handoff|observe_candidate|observe_no_diff_candidate|observe_published_candidate|verify_handoff_pull_request_head|BaseSyncMode|landing_wait_gate_cleared|review_gate|run_private_vcs_operation|BaselineHoldStatus|CheckState|ClaimedKnownRed|KnownRedUnconfirmed|PullRequestStatus|WORKTREE_IDENTITY_INPUT_KEYS|WorktreeGcOptions|WorktreeGcRecovery|WorktreeGcResult|WorktreeReclaimReport|baseline_hold_status|classify_rollup_context|collect_worktrees|compose_squash_merge_message|fetch_remote_base|judge_light_delivery|judge_light_delivery_with_key|recorded_baseline_hold_status|review_skip_decision|run_deferral_probe|run_review_skip_guard|run_worktree_has_reclaim_output|run_worktree_paths|validate_claim_new_paths|verify_claimed_known_red|verify_claimed_known_red_base|provider_supports_continuity|candidate_commit_completion_hold|candidate_completion_hold"
for entry in "$engine_src"/*; do
  module="$(basename "$entry")"
  module="${module%.rs}"
  case "$module" in
    context | lib | sandbox_spawn | tests) continue ;;
  esac
  if [[ -d "$entry" || "$entry" == *.rs ]]; then
    engine_spawn_forbidden="${engine_spawn_forbidden}|${module}"
  fi
done
if ! super_chains_into "$engine_src" sandbox_spawn.rs "$engine_spawn_forbidden" crate-root; then
  echo "orbit-engine sandbox_spawn must not name any crate:: module except context"
  fail=1
fi
if ! super_chains_into "$engine_src/activity_job" "" DECLARED_FAILURE_EVIDENCE_KEY; then
  echo "orbit-engine activity_job children must read DECLARED_FAILURE_EVIDENCE_KEY from context::dispatch_contract, not the activity_job root"
  fail=1
fi

# [ORB-24781] `app::run::record` (a run record's lifecycle: queries, cancellation,
# reconciliation and drain controls) sits below the pipeline (submission,
# admission and worker execution), which lives in `app::run::pipeline` and is
# reached through the names `app/run/mod.rs` re-exports from it. Run owns its
# audit trail (`audit_record`), worker-exit evidence and scope reads
# (`worker_exit`, `worker_scope`) and definition reads (`definition`); pipeline
# imports those and never the reverse. A path, a grouped tree or a `super::`
# chain from production code under `app/run/record` that names `app::run::pipeline` or
# one of those re-exports (derived, so a new export is covered without being
# listed) is a reintroduced edge. The catalog re-exports of `app::run` stay
# legal for run.
run_app_root="$core_src/app/run"
if [[ ! -d "$run_app_root/pipeline" || ! -f "$run_app_root/mod.rs" ]]; then
  echo "dependency scan path missing: $run_app_root/pipeline" >&2
  fail=1
else
  run_pipeline_paths="$(python3 - "$run_app_root/mod.rs" <<'PY'
import pathlib, re, sys
source = pathlib.Path(sys.argv[1]).read_text()
names = []
for tree in re.findall(r"\buse\s+pipeline::([^;]+);", source):
    for member in re.sub(r"[{}\s]+", " ", tree).split(","):
        words = member.split()
        if words:
            names.append(words[-1].rsplit("::", 1)[-1])
print("|".join(["crate::app::run::pipeline", *(f"crate::app::run::{name}" for name in sorted(set(names)))]))
PY
)"
  if ! super_chains_into "$core_src" app/run/record "$run_pipeline_paths" named-path; then
    echo "orbit-core app::run::record must not reach app::run::pipeline; run owns its audit writer, worker-exit evidence and definition reads"
    fail=1
  fi
fi

# [ORB-25492] orbit-web: api and serve sit above state, projections and
# the leaves, including runtime_memo. Production code in the lower modules
# names neither api nor serve.
# [ORB-38722] host_tunnels sits below state (sharing HostApiErrorCode through
# the host_api_error leaf), so host_tunnels.rs must not name state, and
# host_api_error.rs names none of api, serve, state or host_tunnels.
# A missing scan root fails closed. Tests are skipped inside module_paths_into.
web_src="$repo_root/crates/orbit-web/src"
for module in \
  state projections.rs connect.rs host_tunnels.rs health.rs \
  assets.rs shutdown.rs runtime_memo.rs; do
  if ! module_paths_into "$web_src" "$module" 'api|serve'; then
    echo "orbit-web ${module} must not name api or serve"
    fail=1
  fi
done
if ! module_paths_into "$web_src" host_tunnels.rs state; then
  echo "orbit-web host_tunnels.rs must not name state"
  fail=1
fi
if ! module_paths_into "$web_src" host_api_error.rs 'api|serve|state|host_tunnels'; then
  echo "orbit-web host_api_error.rs must not name api, serve, state or host_tunnels"
  fail=1
fi

# [ORB-40291] Inside orbit-web api, the shared helpers sit below the handlers
# that import them, and task handlers read workspace identity and ownership
# from workspaces, never the reverse.
if ! module_paths_into "$web_src" api/helpers.rs routines; then
  echo "orbit-web api/helpers.rs must not name routines; shared responses belong in helpers"
  fail=1
fi
if ! super_chains_into "$web_src" api/workspaces 'crate::api::tasks' named-path; then
  echo "orbit-web api/workspaces must not name api::tasks; tasks reads workspace identity from workspaces"
  fail=1
fi

# [ORB-26098] orbit-tools: `builtin` sits above every other crate-root module.
# Only `lib.rs` (its re-exports), `registry.rs` (through `register_builtins`)
# and `github_cli.rs` (the documented re-exports of builtin GitHub builders)
# name it; any other crate-root module's production code, `super::` chains
# and grouped trees included, must not. Shared pieces live in crate-root
# leaves (`gh_request`, `github_run_log_cache`, `task_guarded_selectors`).
# Modules are enumerated, so a new one is covered without being listed. A
# missing scan root fails closed. Tests are skipped inside module_paths_into.
tools_src="$repo_root/crates/orbit-tools/src"
if [[ ! -d "$tools_src/builtin" ]]; then
  echo "dependency scan path missing: $tools_src/builtin" >&2
  exit 1
fi
for entry in "$tools_src"/*; do
  module="$(basename "$entry")"
  case "$module" in
    builtin | lib.rs | registry.rs | github_cli.rs | tests) continue ;;
  esac
  if [[ -d "$entry" || "$module" == *.rs ]]; then
    if ! module_paths_into "$tools_src" "$module" builtin; then
      echo "orbit-tools ${module} must not name builtin; move the shared piece into a crate-root leaf"
      fail=1
    fi
  fi
done

# [ORB-39282] `context` sits below `plugin`: the per-call ToolContext carries
# the plugin program grants, the brokered caller and the broker call, which
# live in context.rs, and `plugin` re-exports them. context.rs must not name
# `plugin`, or context, tool, program_policy and plugin form one cycle again.
if ! module_paths_into "$tools_src" context.rs plugin; then
  echo "orbit-tools context.rs must not name plugin; a type ToolContext carries lives in context.rs"
  fail=1
fi

# The registry builds the builtin catalog and reads MCP rules and plugin
# bindings. Neither lower module may reach back into the registry.
for module in mcp plugin; do
  if ! module_paths_into "$tools_src" "$module" registry ToolRegistry; then
    echo "orbit-tools ${module} must not name registry or ToolRegistry"
    fail=1
  fi
done

# [ORB-38723] `gh_budget` is the request-budget clock leaf below `github_auth`
# and `github_quota`. `github_auth` must not name `github_quota` (the quota
# guard reads its credentials, not the reverse), and the leaf names neither.
if ! module_paths_into "$tools_src" github_auth github_quota; then
  echo "orbit-tools github_auth must not name github_quota; shared budget clock items belong in gh_budget.rs"
  fail=1
fi
if ! module_paths_into "$tools_src" gh_budget.rs 'github_quota|github_auth'; then
  echo "orbit-tools gh_budget.rs must not name github_quota or github_auth; it is the leaf below both"
  fail=1
fi

# [ORB-31886] `mcp` imports `mcp_result` (the result mapping and manifest
# check), and `McpExpectedTool` lives in `mcp_result` because both units need
# it. The lower unit must not name `mcp`, or the pair forms an import cycle
# (STD-02 R39). The `McpBackend` check covers the `pub use mcp::McpBackend`
# re-export in `plugin/mod.rs`: a `super::McpBackend` edge resolves to `mcp`
# without spelling it [ORB-32023].
if ! module_paths_into "$tools_src/plugin" mcp_result.rs mcp McpBackend; then
  echo "orbit-tools plugin mcp_result.rs must not name mcp or McpBackend; shared items belong in mcp_result.rs"
  fail=1
fi

# [ORB-28388, ORB-28389] orbit-runtime layers: `base` names none of `stored`,
# `host` or `run` (or their crate-root re-exports); `stored` names only `base`
# among the four layers; `host` names only `base` and `stored` and never `run`.
# Missing layer directories fail closed.
runtime_src="$repo_root/crates/orbit-runtime/src"
runtime_run_names='run|Run|engine|recovery_decision|run_input|upgrade_handover|worker_coordination|pipeline_poll_wait_override|with_pipeline_poll_wait|check_worker_host_input|check_worker_search_scope|is_coordination_tool'
runtime_host_names='host|Host|assets|command_exec|git_sandbox|scripts|tool_exec|task_pr_forge|plugin|host_resource|host_signal|AdmissionCrewSettings|with_host_load_sampling_wait'
runtime_stored_names='stored|Stored|JobRuns|audit|workspace|recovery_authority|context|with_owner_read_retry_wait'
if ! super_chains_into "$runtime_src" base \
  "${runtime_stored_names}|${runtime_host_names}|${runtime_run_names}" crate-root; then
  echo "orbit-runtime base must not name stored, host or run"
  fail=1
fi
if ! super_chains_into "$runtime_src" stored \
  "${runtime_host_names}|${runtime_run_names}" crate-root; then
  echo "orbit-runtime stored must not name host or run"
  fail=1
fi
if ! super_chains_into "$runtime_src" host "$runtime_run_names" crate-root; then
  echo "orbit-runtime host must not name run"
  fail=1
fi

# [ORB-28456] The chain is the whole crate: beside `lib.rs`, a top-level module
# is one of the four layers, or test code (`tests`, `tests.rs`, `*_tests.rs`).
for runtime_entry in "$runtime_src"/*; do
  [[ -d "$runtime_entry" || "$runtime_entry" == *.rs ]] || continue
  runtime_module="${runtime_entry##*/}"
  case "$runtime_module" in
    base | stored | host | run | base.rs | stored.rs | host.rs | run.rs | lib.rs) continue ;;
    tests | tests.rs | *_tests.rs) continue ;;
  esac
  echo "orbit-runtime ${runtime_module} is outside the base, stored, host and run layers; move it into the layer it belongs to"
  fail=1
done

# The builder is composition-only: a lower layer must not name it, nor an item
# it owns that `lib.rs` re-exports at the crate root (`crate::Name` resolves to
# `builder::Name`). An alias of the builder module itself (`pub use
# crate::builder as Name;`) is one of those names too [ORB-32629]. The names
# are derived from `lib.rs`, including chains through root aliases, so a new
# builder export is covered without being listed. A re-export of an item
# another layer owns, such as `base::binding`, stays legal. A glob re-export
# of the builder cannot be enumerated and fails the guard.
if [[ -f "$runtime_src/lib.rs" ]]; then
  runtime_builder_info="$(python3 - "$runtime_src/lib.rs" <<'PY'
import pathlib, re, sys
source = pathlib.Path(sys.argv[1]).read_text()
# Expand each use tree with its prefix, preserving the bound name of aliases.
# Ignore comments and string literals so examples do not become exports.
token = re.compile(
    r"(?P<line>//[^\n]*)|(?P<block>/\*)"
    r'|(?P<raw>(?:br|cr|r)(?P<hashes>\#*)")'
    r'|(?P<literal>(?:b|c)?"(?:\\[\s\S]|[^"\\])*"'
    r"|b?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|[^\n])|[^'\\\n])')"
    r"|::|r\#[^\W\d]\w*|[^\W\d]\w*|\S"
)
tokens = []
index = 0
while match := token.search(source, index):
    index = match.end()
    if match.lastgroup in ("line", "literal"):
        continue
    if match.group("block") is not None:
        depth = 1
        while depth and (delimiter := re.search(r"/\*|\*/", source[index:])):
            depth += 1 if delimiter.group() == "/*" else -1
            index += delimiter.end()
        if depth:
            break
    elif match.group("raw") is not None:
        end = source.find('"' + match.group("hashes"), index)
        if end == -1:
            break
        index = end + 1 + len(match.group("hashes"))
    else:
        tokens.append(match.group())


def use_tree(index, prefix=()):
    while index + 1 < len(tokens) and tokens[index + 1] == "::":
        prefix += (tokens[index].removeprefix("r#"),)
        index += 2
    if index < len(tokens) and tokens[index] == "{":
        index += 1
        while index < len(tokens) and tokens[index] != "}":
            index = use_tree(index, prefix)
            if index < len(tokens) and tokens[index] == ",":
                index += 1
            else:
                break
        return index + 1
    if index >= len(tokens):
        return index
    path = prefix + (tokens[index].removeprefix("r#"),)
    index += 1
    bound = path[-2] if path[-1] == "self" and len(path) > 1 else path[-1]
    if index + 1 < len(tokens) and tokens[index] == "as":
        bound = tokens[index + 1].removeprefix("r#")
        index += 2
    # In `lib.rs`, `crate::`, `self::` and a bare path all name the crate root.
    relative = path
    while relative[:1] in (("crate",), ("self",)) and len(relative) > 1:
        relative = relative[1:]
    qualified = path[:1] in (("crate",), ("self",)) and len(path) > 1
    bindings.append((relative, bound, qualified))
    return index


bindings = []
root_modules = set()


def strip_raw_identifier(token):
    # Raw identifiers name the same item as the plain spelling, so cfg and
    # macro namespace comparisons use one canonical spelling [ORB-33176].
    return token[2:] if token.startswith("r#") else token


def cfg_attribute_gates(attribute):
    # `attribute` holds the tokens between `[` and `]`. Returns True when the
    # attribute can make its item absent from some configuration. Walk only
    # cfg_attr branches whose predicates can hold; unknown predicates remain
    # conservative. Nested attributes are split at top-level commas.
    pending = [attribute]
    while pending:
        current = pending.pop()
        head = [strip_raw_identifier(token) for token in current[:2]]
        if head == ["cfg", "("]:
            if cfg_predicate_value(current[2:-1])[0] is not True:
                return True
        elif head == ["cfg_attr", "("] and current[-1:] == [")"]:
            inner = current[2:-1]
            condition, at = cfg_predicate_value(inner)
            if condition is False or inner[at:at + 1] != [","]:
                continue
            depth = 0
            start = at + 1
            for cursor in range(start, len(inner) + 1):
                if cursor < len(inner) and inner[cursor] in ("(", "[", "{"):
                    depth += 1
                elif cursor < len(inner) and inner[cursor] in (")", "]", "}"):
                    depth -= 1
                elif depth == 0 and (cursor == len(inner) or inner[cursor] == ","):
                    if cursor > start:
                        pending.append(inner[start:cursor])
                    start = cursor + 1
    return False


def cfg_gates_module(index):
    # A cfg attribute makes the declaration conditional: it is absent from at
    # least one configuration, such as `cfg(any())` everywhere or `cfg(test)`
    # in production. Rust then resolves the same name through an active `use`
    # alias in that configuration, so a conditional module must not hide the
    # alias from the fixed-point builder alias resolver below. `cfg(all())`
    # and `cfg(not(any()))` hold in every configuration, so the module is always
    # declared and keeps
    # the type namespace of a same-named value alias [ORB-33008].
    return any(cfg_attribute_gates(attribute) for attribute in item_attributes(index))


def cfg_predicate_value(attribute, at=0):
    # Constant-fold the cfg predicate that starts at `attribute[at]`. Returns
    # `(value, next)`: True or False when every configuration agrees (`all()`,
    # `any()`, `not(..)`, `true`, `false` and trailing commas fold), None when
    # it depends on the build (`test`, `feature = ".."`) or cannot be parsed.
    stack = []
    while True:
        has_value = True
        if at >= len(attribute):
            return None, at
        name = strip_raw_identifier(attribute[at])
        at += 1
        if attribute[at:at + 1] == ["="]:
            # The string literal after `=` was dropped by the tokenizer.
            value, at = None, at + 1
        elif attribute[at:at + 1] == ["("]:
            stack.append((name, []))
            at += 1
            if attribute[at:at + 1] != [")"]:
                continue
            value = None  # The empty list is folded below.
            has_value = False
        else:
            value = {"true": True, "false": False}.get(name)

        while stack:
            name, values = stack[-1]
            if has_value:
                values.append(value)
                if attribute[at:at + 1] == [","]:
                    at += 1
                elif attribute[at:at + 1] != [")"]:
                    return None, len(attribute)
            if attribute[at:at + 1] != [")"]:
                break
            at += 1
            stack.pop()
            if name == "any":
                value = (True if True in values
                         else False if all(entry is False for entry in values) else None)
            elif name == "all":
                value = (False if False in values
                         else True if all(entry is True for entry in values) else None)
            elif name == "not" and len(values) == 1 and values[0] is not None:
                value = not values[0]
            else:
                value = None
            has_value = True
        else:
            return value, at


def applied_cfg_values(attribute):
    # Yield the folded value of every `cfg(..)` the attribute always applies:
    # itself, or the ones inside a `cfg_attr(<always true>, ..)`.
    # Raw identifiers name the same attribute as the plain spelling.
    head = [strip_raw_identifier(token) for token in attribute[:2]]
    if head == ["cfg", "("] and attribute[-1:] == [")"]:
        yield cfg_predicate_value(attribute[2:-1])[0]
    elif head == ["cfg_attr", "("] and attribute[-1:] == [")"]:
        inner = attribute[2:-1]
        condition, at = cfg_predicate_value(inner)
        if condition is not True or inner[at:at + 1] != [","]:
            return
        depth = 0
        start = at + 1
        for cursor in range(start, len(inner) + 1):
            if cursor < len(inner) and inner[cursor] in ("(", "[", "{"):
                depth += 1
            elif cursor < len(inner) and inner[cursor] in (")", "]", "}"):
                depth -= 1
            elif depth == 0 and (cursor == len(inner) or inner[cursor] == ","):
                if cursor > start:
                    yield from applied_cfg_values(inner[start:cursor])
                start = cursor + 1


def attributes_remove_item(attributes):
    # An item whose attributes always apply a cfg that is false in every
    # configuration never exists, nor does anything inside it. This covers
    # `cfg(any())`, `cfg(not(all()))`, trailing commas, `cfg(false)` and an
    # always-applied `cfg_attr(all(), cfg(any()))`.
    return any(value is False
               for attribute in attributes
               for value in applied_cfg_values(attribute))


def cfg_removes_item(index):
    return attributes_remove_item(item_attributes(index))


def item_attributes(index):
    # Yield the token lists of the attributes directly preceding the item whose
    # keyword is at `index`, nearest first, skipping a `pub`/`pub(...)` prefix.
    item_start = index
    if item_start and tokens[item_start - 1] == ")":
        depth = 0
        for cursor in range(item_start - 1, -1, -1):
            if tokens[cursor] == ")":
                depth += 1
            elif tokens[cursor] == "(":
                depth -= 1
                if depth == 0:
                    if cursor and tokens[cursor - 1] == "pub":
                        item_start = cursor - 1
                    break
    elif item_start and tokens[item_start - 1] == "pub":
        item_start -= 1

    while item_start and tokens[item_start - 1] == "]":
        end = item_start - 1
        depth = 0
        opening = None
        for cursor in range(end, -1, -1):
            if tokens[cursor] == "]":
                depth += 1
            elif tokens[cursor] == "[":
                depth -= 1
                if depth == 0:
                    opening = cursor
                    break
        if opening is None or opening == 0 or tokens[opening - 1] != "#":
            return
        yield tokens[opening + 1:end]
        item_start = opening - 1


def inner_attributes(opening):
    # Yield the token lists of the inner attributes at the start of the body
    # that opens at `opening`. An unterminated attribute ends the walk with
    # None so callers can treat the body as unparseable.
    cursor = opening + 1
    while tokens[cursor:cursor + 3] == ["#", "!", "["]:
        depth = 0
        end = None
        for position in range(cursor + 2, len(tokens)):
            if tokens[position] == "[":
                depth += 1
            elif tokens[position] == "]":
                depth -= 1
                if depth == 0:
                    end = position
                    break
        if end is None:
            yield None
            return
        yield tokens[cursor + 3:end]
        cursor = end + 1


def inner_cfg_gates_body(opening):
    # Inner attributes at the start of a module body configure the module
    # itself, so `mod name { #![cfg(any())] ... }` is absent from some
    # configuration just as an outer cfg on the declaration would be.
    return any(attribute is not None and cfg_attribute_gates(attribute)
               for attribute in inner_attributes(opening))


def inner_cfg_removes_body(opening):
    # The same inner attributes remove the module from every configuration.
    return attributes_remove_item(
        attribute for attribute in inner_attributes(opening) if attribute is not None)


# Recognize the simple item-forwarding macro form without treating arbitrary
# macro arguments as exports. In particular, `stringify!` does not emit items.
def forwarder_name(cursor):
    head = tokens[cursor:cursor + 7]
    if head[:2] != ["macro_rules", "!"] or head[3:6] != ["{", "(", "$"]:
        return None
    variable = head[6]
    # The `;` after the transcriber is optional before the closing brace.
    if tokens[cursor + 7:cursor + 16] == [
        ":", "item", ")", "=", ">", "{", "$", variable, "}",
    ] and (tokens[cursor + 16:cursor + 17] == ["}"]
           or tokens[cursor + 16:cursor + 18] == [";", "}"]):
        return strip_raw_identifier(head[2])
    return None


def has_macro_export(cursor):
    # True when `#[macro_export]` (with or without arguments) is among the
    # attributes directly preceding the item that starts at `cursor`.
    while cursor and tokens[cursor - 1] == "]":
        depth = 0
        for position in range(cursor - 1, -1, -1):
            if tokens[position] == "]":
                depth += 1
            elif tokens[position] == "[":
                depth -= 1
                if depth == 0:
                    if position == 0 or tokens[position - 1] != "#":
                        return False
                    if tokens[position + 1:position + 2] == ["macro_export"]:
                        return True
                    cursor = position - 1
                    break
        else:
            return False
    return False


def is_macro_use_module(opening):
    # `#[macro_use] mod name {` keeps the module's macro_rules in textual scope
    # after the module, so they behave like crate-root definitions.
    if opening < 2 or tokens[opening - 2] != "mod":
        return False
    item_start = opening - 2
    if item_start and tokens[item_start - 1] == ")":
        depth = 0
        for cursor in range(item_start - 1, -1, -1):
            if tokens[cursor] == ")":
                depth += 1
            elif tokens[cursor] == "(":
                depth -= 1
                if depth == 0:
                    if cursor and tokens[cursor - 1] == "pub":
                        item_start = cursor - 1
                    break
    elif item_start and tokens[item_start - 1] == "pub":
        item_start -= 1
    while item_start and tokens[item_start - 1] == "]":
        end = item_start - 1
        depth = 0
        for cursor in range(end, -1, -1):
            if tokens[cursor] == "]":
                depth += 1
            elif tokens[cursor] == "[":
                depth -= 1
                if depth == 0:
                    if cursor == 0 or tokens[cursor - 1] != "#":
                        return False
                    if tokens[cursor + 1:cursor + 2] == ["macro_use"]:
                        return True
                    item_start = cursor - 1
                    break
        else:
            return False
    return False

# Only `use` items at the crate root bind crate-root names. A `use` inside an
# inline module (or any brace block) binds its names there, so it must not
# widen the crate-root builder set, and neither does a `use` token inside a
# macro invocation such as `stringify!(pub use crate::builder as Name;)`.
# Braces inside a collected crate-root `use` tree are skipped with the tree;
# other braces, parentheses and brackets track nesting depth.
# Item forwarders follow Rust's textual `macro_rules!` scope: only a definition
# at the crate root (or in a `#[macro_use]` module chain) before the call is
# visible there, and a later same-named definition shadows an earlier one.
# A same-spelled macro private to another module is not the root forwarder.
# A `#[macro_export]` forwarder, wherever it is defined, also binds its name in
# the crate-root path namespace, so a qualified `crate::name!` or `self::name!`
# call resolves to it regardless of textual scope or order.
# Only a definition the compiler sees installs that binding: tokens under
# `stringify!` are a string, and a module (or macro) whose cfg is false in every
# configuration, by an outer or leading inner attribute, never exists, so
# neither registers an export.
exported_macros = set()
inert_scopes = []
for position, value in enumerate(tokens):
    if value in ("{", "(", "["):
        inert_scopes.append(
            (position >= 2 and tokens[position - 1] == "!"
             and tokens[position - 2] == "stringify")
            or (value == "{" and position >= 2 and tokens[position - 2] == "mod"
                and (cfg_removes_item(position - 2)
                     or inner_cfg_removes_body(position))))
    elif value in ("}", ")", "]"):
        if inert_scopes:
            inert_scopes.pop()
    elif (value == "macro_rules" and not any(inert_scopes)
            and has_macro_export(position) and not cfg_removes_item(position)):
        name = forwarder_name(position)
        if name is not None:
            exported_macros.add(name)
# A forwarder that an inline module re-exports (`mod macros { macro_rules! emit
# {...} pub(crate) use emit; }`) is reachable by path as `macros::emit`, and a
# root `use macros::emit;` binds that macro in the root path namespace whatever
# same-named textual macro sits at the crate root. Only a `use` of a forwarder
# defined in the same module path installs the binding: a stringifier of that
# name there shadows the forwarder, so it does not [ORB-33333].
module_forwarders = {}
module_stack = []
module_macros = {}
for position, value in enumerate(tokens):
    if value in ("{", "(", "["):
        name = None
        if (value == "{" and position >= 2 and tokens[position - 2] == "mod"
                and not cfg_removes_item(position - 2)
                and not inner_cfg_removes_body(position)):
            name = tokens[position - 1].removeprefix("r#")
        module_stack.append(name)
        continue
    if value in ("}", ")", "]"):
        if module_stack:
            module_stack.pop()
        continue
    if None in module_stack:
        continue
    path = tuple(module_stack)
    if value == "macro_rules" and path:
        local = module_macros.setdefault(path, set())
        name = forwarder_name(position)
        if name is not None:
            local.add(name)
        elif (position + 2 < len(tokens) and tokens[position + 1] == "!"
                and not cfg_gates_module(position)):
            local.discard(tokens[position + 2])
    elif value == "use" and path and not cfg_removes_item(position):
        first_binding = len(bindings)
        use_tree(position + 1)
        for relative, bound, _qualified in bindings[first_binding:]:
            if (len(relative) == 1 and relative[0] in module_macros.get(path, ())
                    and bound != "_"):
                module_forwarders.setdefault(path, set()).add(bound)
        del bindings[first_binding:]
# A `#[cfg(...)]` definition may be absent from some configuration, such as
# `cfg(any())` everywhere, where the forwarder stays visible, so a conditional
# non-forwarder definition does not shadow it. The same holds for a definition
# inside a `#[macro_use]` module whose declaration or body is gated, by an outer
# attribute or a leading inner `#![cfg]`: the whole module may be absent, so its
# non-forwarder macros never shadow, however they are gated themselves.
# A root `use` of a forwarder binds its name in the path namespace, so a
# qualified call through that import resolves to the forwarder even without
# `#[macro_export]`. `use` is order-independent, so rescan until no new
# exported forwarder binding appears; each pass rebuilds the bindings from
# scratch. Macro namespace sets store canonical plain spellings for definitions,
# imports, lookups and shadowing. Any root path-namespace forwarder (from
# `#[macro_export]` or a root `use`) is also callable by its bare name unless a
# nearer textual definition of that name shadows it.
while True:
    exported_before = len(exported_macros)
    shadowed_macros = set()
    bindings = []
    root_modules = set()
    item_macros = set()
    visible_scopes = []
    gated_scopes = []
    depth = 0
    index = 0
    forwarded_end = None
    while index < len(tokens):
        value = tokens[index]
        if (value == "macro_rules" and all(visible_scopes)
                and not cfg_removes_item(index)):
            name = forwarder_name(index)
            if name is not None:
                item_macros.add(name)
                shadowed_macros.discard(name)
            elif (index + 2 < len(tokens) and tokens[index + 1] == "!"
                    and not any(gated_scopes) and not cfg_gates_module(index)):
                name = strip_raw_identifier(tokens[index + 2])
                item_macros.discard(name)
                shadowed_macros.add(name)
        callee = strip_raw_identifier(value)
        qualified = (index >= 2 and tokens[index - 1] == "::"
                     and tokens[index - 2] in ("crate", "self")
                     and (index < 3 or tokens[index - 3] != "::"))
        unqualified = index == 0 or tokens[index - 1] != "::"
        if (depth == 0 and index + 2 < len(tokens)
                and ((unqualified and (callee in item_macros
                                       or (callee in exported_macros
                                           and callee not in shadowed_macros)))
                     or (qualified and callee in exported_macros))
                and tokens[index + 1] == "!" and tokens[index + 2] in ("(", "[", "{")):
            opening = tokens[index + 2]
            closing = {"(": ")", "[": "]", "{": "}"}[opening]
            nesting = 1
            end = index + 3
            while end < len(tokens) and nesting:
                nesting += (tokens[end] == opening) - (tokens[end] == closing)
                end += 1
            if nesting == 0:
                # A call whose path carries an always-false cfg never expands, so
                # its arguments bind nothing and are skipped whole. A `self::` or
                # `crate::` path starts two tokens back [ORB-33334].
                if cfg_removes_item(index - 2 if qualified else index):
                    index = end
                    continue
                forwarded_end = end - 1
                index += 3
                continue
        if index == forwarded_end:
            forwarded_end = None
            index += 1
            continue
        # An inline root module whose body opens with a gating inner cfg, such as
        # `#![cfg(test)]` beside an always-true outer cfg, is absent from some
        # configuration too, so it is not an always-declared root module [ORB-33172].
        if (value == "mod" and depth == 0 and index + 1 < len(tokens)
                and not cfg_gates_module(index)
                and not (tokens[index + 2:index + 3] == ["{"] and inner_cfg_gates_body(index + 2))):
            root_modules.add(tokens[index + 1].removeprefix("r#"))
        if value == "use" and depth == 0:
            first_binding = len(bindings)
            end = use_tree(index + 1)
            if cfg_removes_item(index):
                del bindings[first_binding:]
            else:
                for relative, bound, qualified in bindings[first_binding:]:
                    # Bare imports prefer textual macros, then the root path
                    # namespace (including exports from ordinary child modules),
                    # skipping any name a nearer textual definition shadows.
                    macro_namespace = (
                        exported_macros if qualified
                        else item_macros | (exported_macros - shadowed_macros)
                    )
                    if bound == "_":
                        continue
                    if len(relative) == 1 and relative[0] in macro_namespace:
                        exported_macros.add(bound)
                    elif len(relative) > 1 and relative[-1] in module_forwarders.get(
                            tuple(segment.removeprefix("r#") for segment in relative[:-1]), ()):
                        exported_macros.add(bound)
            index = end + 1 if end < len(tokens) and tokens[end] == ";" else end
            continue
        if value in ("{", "(", "["):
            depth += 1
            visible_scopes.append(
                value == "{" and is_macro_use_module(index)
                and not cfg_removes_item(index - 2) and not inner_cfg_removes_body(index))
            gated_scopes.append(visible_scopes[-1] and (
                cfg_gates_module(index - 2) or inner_cfg_gates_body(index)))
        elif value in ("}", ")", "]"):
            depth = max(0, depth - 1)
            if visible_scopes:
                visible_scopes.pop()
                gated_scopes.pop()
        index += 1
    if len(exported_macros) == exported_before:
        break
# Resolve all root bindings to a fixed point: a later binding can provide an
# alias used by an earlier one, and any number of aliases can form a chain.
# A declared root module occupies the type namespace. A builder function can
# share its spelling in the value namespace, but cannot make paths through that
# module builder-owned. The builder module itself is the initial exception.
names = {"builder"}
while True:
    previous = len(names)
    for relative, bound, _qualified in bindings:
        if (relative and relative[0] in names
                and (relative[0] == "builder" or relative[0] not in root_modules)):
            if relative[-1] == "*":
                print("builder glob re-export", file=sys.stderr)
                sys.exit(1)
            if bound != "_":
                names.add(bound)
    if len(names) == previous:
        break
print("|".join(sorted(names)) + ":" + "|".join(sorted((names & root_modules) - {"builder"})))
PY
)" || {
    echo "orbit-runtime lib.rs must not glob re-export builder: name each item so lower layers cannot reach it"
    fail=1
    runtime_builder_info=builder:
  }
else
  runtime_builder_info=builder:
fi
runtime_builder_names="${runtime_builder_info%%:*}"
runtime_builder_module_collisions="${runtime_builder_info#*:}"

# Inherent methods can hide upward edges from module-path scans. Check
# accessor dispatch as well as the composition-only builder module.
for layer in base stored host; do
  case "$layer" in
    base) forbidden_accessors='stored|stored_mut|host|host_mut|run|run_mut' ;;
    stored) forbidden_accessors='host|host_mut|run|run_mut|task_pr_forge' ;;
    host) forbidden_accessors='run|run_mut' ;;
  esac
  if ! super_chains_into "$runtime_src" "$layer" "$runtime_builder_names" crate-root include-tests "" "$runtime_builder_module_collisions"; then
    echo "orbit-runtime ${layer} must not name builder or its crate-root re-exports"
    fail=1
  fi
  if ! super_chains_into "$runtime_src" "$layer" "$forbidden_accessors" accessors include-tests; then
    echo "orbit-runtime ${layer} must not call upward layer accessors"
    fail=1
  fi
done

# orbit-common: `error` sits below `fs`, and `security` below the test helpers.
# Lock-timeout evidence and access classification live in `error`, and the
# scoped-environment counter in `env`. A `crate::` path, grouped tree, alias,
# re-export or `super::` chain into the forbidden module restores the edge.
common_src="$repo_root/crates/orbit-common/src"
if ! super_chains_into "$common_src" error 'crate::fs' named-path; then
  echo "orbit-common error must not name fs"
  fail=1
fi
if ! super_chains_into "$common_src" security 'crate::test_env' named-path; then
  echo "orbit-common security must not name test_env"
  fail=1
fi
# A crate-root re-export would give either module's items a `crate::Name`
# spelling that the two checks above cannot trace back to it. A root `use` whose
# path starts at the standard library (`use std::fs as std_fs;`, `use std::{fs,
# io};`) names the external crate, not the local module, so it is not one.
if dependency_matches -nUP '^\s*(pub(\([^)]*\))?\s+)?use\s+(?!(::\s*)?(std|core|alloc)\s*::)[^;]*\b(fs|test_env)\b' "$common_src/lib.rs"; then
  echo "orbit-common lib.rs must not re-export fs or test_env at the crate root"
  fail=1
fi

# orbit-mcp keeps tool-name translation below both the adapter and error
# renderer. Neither shared leaf may reach back into its consumers.
mcp_src="$repo_root/crates/orbit-mcp/src"
if ! module_paths_into "$mcp_src" error.rs adapter; then
  echo "orbit-mcp error must not import adapter"
  fail=1
fi
if ! module_paths_into "$mcp_src" name_map.rs 'adapter|error'; then
  echo "orbit-mcp name_map must not import adapter or error"
  fail=1
fi

if [[ "$fail" -ne 0 ]]; then
  exit 1
fi

echo "dependency direction guard passed"

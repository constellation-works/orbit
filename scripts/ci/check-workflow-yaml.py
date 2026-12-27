#!/usr/bin/env python3
"""Parse GitHub Actions workflows and guard the Homebrew shell boundary.

GitHub creates no jobs for a workflow it cannot parse. A platform leg
such as the macOS sandbox job then disappears from the PR checks instead of
failing, so a syntax error there stays silent until someone notices red on
the branch tip (a trailing `generation_root::` once disabled it for every
merge).

The npm smoke step must download the MCP publisher only at its reviewed version
and digest, and must verify the archive before it extracts anything. The
reviewed pin and those rules are checked here too.

PyYAML is required under GitHub Actions; a local run without it warns and
skips, mirroring the soft-presence of the other optional guardrail tools.
"""

from pathlib import Path
import os
import re
import shlex
import sys

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github" / "workflows"
SMOKE_WORKFLOW = "smoke-npm-install.yml"
PUBLISHER_STEP = "Download and verify the pinned MCP publisher"
# The reviewed MCP publisher: its release and the SHA-256 of each archive the
# smoke step may download. Bumping the publisher is a reviewed change here.
PUBLISHER_VERSION = "v1.8.1"
PUBLISHER_DIGESTS = {
    "linux_amd64": "a06c9096dcb9727c13555b6be26c7effa707b01f06a4c561ba7a3635443cf2cc",
    "darwin_arm64": "e45e520892460732a4bdf37255576415d4a53ec171f8b913faf15bb1aef7cb77",
}
# Each uname pair maps to its digest key and archive name in the step's case arms.
PUBLISHER_ARMS = {
    "Linux:x86_64": ("linux_amd64", "mcp-publisher_linux_amd64.tar.gz"),
    "Darwin:arm64": ("darwin_arm64", "mcp-publisher_darwin_arm64.tar.gz"),
}
PUBLISHER_URL = ('publisher_url="https://github.com/modelcontextprotocol/registry/'
                 'releases/download/${publisher_version}/${publisher_asset}"')
RESOLVE_CALL = 'resolve_publisher "$(uname -s):$(uname -m)"'
VERIFY = 'verify_sha256 "$archive" "$publisher_sha256"'
VERIFY_HASH = 'actual_sha256="$(shasum -a 256 "$archive" | awk \'{print $1}\')"'
VERIFY_EQUALS = frozenset({
    '[[ "$actual_sha256" == "$expected_sha256" ]]',
    '[[ "$expected_sha256" == "$actual_sha256" ]]',
})
ALLOWED_TRAILING = frozenset({"chmod 755 mcp-publisher", "chmod +x mcp-publisher"})
PROTECTED_VARS = frozenset({
    "publisher_version", *(f"{key}_sha256" for key in PUBLISHER_DIGESTS),
    "publisher_asset", "publisher_sha256", "publisher_url", "archive",
})
FORBIDDEN_COMMANDS = frozenset({
    "eval", "source", ".", "alias", "shopt", "enable", "unset",
    "declare", "typeset", "read", "mapfile", "readarray", "exec",
    "command", "builtin",
})
FORBIDDEN_ENV_KEYS = frozenset({
    "BASH_ENV", "ENV", "PATH", "LD_PRELOAD", "DYLD_INSERT_LIBRARIES",
    "CURL_HOME", "HOME", "SHELLOPTS", "BASHOPTS", "IFS",
}) | PROTECTED_VARS
ASSIGNMENT_PREFIXES = frozenset({"export", "readonly", "local"})
FUNC_HEADER_RE = re.compile(
    r"^(?:function\s+([A-Za-z_][A-Za-z0-9_]*)(?:\s*\(\s*\))?"
    r"|([A-Za-z_][A-Za-z0-9_]*)\s*\(\s*\))\s*(.*)$"
)
VAR_ASSIGN_RE = re.compile(r"^([A-Za-z_][A-Za-z0-9_]*)\+?=")
PARAM_ASSIGN_RE = re.compile(r"\$\{([A-Za-z_][A-Za-z0-9_]*):?=")
ARCHIVE_MKTEMP_RE = re.compile(r'^archive="\$\(mktemp(?:\s+[^)]*)?\)"$')
NONZERO_EXIT_RE = re.compile(r"^(?:return|exit)\s+([1-9][0-9]*)$")
CURL_FORBIDDEN_FLAGS = frozenset({
    "-K", "--config", "-O", "--remote-name", "--remote-name-all",
    "--next", "-:", "--url", "--output-dir", "-k", "--insecure",
})
CURL_OPTIONS_WITH_VALUE = frozenset({
    "-o", "--output", "--proto", "--proto-redir", "--proto-default",
    "--connect-timeout", "--max-time", "--retry", "--retry-delay",
    "--retry-max-time", "-H", "--header", "-A", "--user-agent",
    "-e", "--referer", "--cacert", "--capath", "--cert", "--key",
    "--resolve", "--interface", "--proxy", "-x", "-w", "--write-out",
})
OTHER_STEP_DOWNLOAD_RE = re.compile(
    r"modelcontextprotocol/registry|mcp-publisher_|\btar\b[^\n]*\bmcp-publisher\b"
)


def _walk_shell(text):
    """Yield `(start, end, state)` tokens tracking Bash quotes and `$(...)` nesting."""
    stack, i, n = ["root"], 0, len(text)
    while i < n:
        ch, state = text[i], stack[-1]
        if state == "single":
            if ch == "'":
                stack.pop()
            yield i, i + 1, "single"
            i += 1
        elif ch == "\\" and i + 1 < n:
            yield i, i + 2, state
            i += 2
        elif ch == "`":
            raise ValueError("backtick command substitution is not permitted in the publisher step")
        elif state == "double":
            if ch == '"':
                stack.pop()
                yield i, i + 1, "double"
                i += 1
            elif ch == "$" and i + 1 < n and text[i + 1] == "(":
                stack.append("cmdsub")
                yield i, i + 2, "cmdsub_open"
                i += 2
            else:
                yield i, i + 1, "double"
                i += 1
        elif ch == "'":
            stack.append("single")
            yield i, i + 1, "single"
            i += 1
        elif ch == '"':
            stack.append("double")
            yield i, i + 1, "double"
            i += 1
        elif ch == "$" and i + 1 < n and text[i + 1] == "(":
            stack.append("cmdsub")
            yield i, i + 2, "cmdsub_open"
            i += 2
        elif ch == "(" and state in ("cmdsub", "paren"):
            stack.append("paren")
            yield i, i + 1, "paren"
            i += 1
        elif ch == ")" and state in ("cmdsub", "paren"):
            popped = stack.pop()
            yield i, i + 1, "cmdsub_close" if popped == "cmdsub" else "paren"
            i += 1
        else:
            yield i, i + 1, state
            i += 1
    if stack != ["root"]:
        raise ValueError("unbalanced quotes or command substitution in the publisher step")


def _strip_comments_and_join(script):
    """Strip unquoted Bash comments and join backslash-continued lines."""
    out, skipping = [], False
    try:
        for start, end, state in _walk_shell(script):
            chunk = script[start:end]
            if skipping:
                if chunk == "\n":
                    skipping = False
                    out.append("\n")
                continue
            if chunk == "\\\n" and state != "single":
                continue
            if (state in ("root", "cmdsub", "paren") and chunk == "#"
                    and (not out or out[-1][-1] in " \t\n;&|({")):
                skipping = True
                continue
            out.append(chunk)
    except ValueError as exc:
        return None, str(exc)
    return "".join(out), None


def _ends_with_unquoted_continuation_op(line):
    """Whether a logical line ends with an unquoted `&&`, `||`, or `|`."""
    roots = [s for s, e, st in _walk_shell(line) if st == "root" and e == s + 1]
    if not roots or roots[-1] != len(line) - 1:
        return False
    if line.endswith(("&&", "||")) and len(roots) >= 2 and roots[-2] == len(line) - 2:
        return True
    return line.endswith("|")


def _split_line_segments(line):
    """Split a logical line on unquoted `;`, `;;`, and block braces `{`/`}`."""
    segments, buf, tokens, idx = [], [], list(_walk_shell(line)), 0

    def flush():
        text = "".join(buf).strip()
        buf.clear()
        if text:
            segments.append(text)

    while idx < len(tokens):
        start, end, state = tokens[idx]
        chunk = line[start:end]
        if state == "root" and end == start + 1:
            if (chunk == ";" and idx + 1 < len(tokens)
                    and tokens[idx + 1][2] == "root"
                    and line[tokens[idx + 1][0]:tokens[idx + 1][1]] == ";"):
                flush()
                segments.append(";;")
                idx += 2
                continue
            if chunk == ";":
                flush()
                idx += 1
                continue
            if chunk == "{" and (start == 0 or line[start - 1] in " \t;)"):
                prefix = "".join(buf).strip()
                if prefix and FUNC_HEADER_RE.match(prefix):
                    buf.append("{")
                    flush()
                else:
                    flush()
                    segments.append("{")
                idx += 1
                continue
            if (chunk == "}" and (start == 0 or line[start - 1] in " \t;}")
                    and (end == len(line) or line[end] in " \t;")):
                flush()
                segments.append("}")
                idx += 1
                continue
        buf.append(chunk)
        idx += 1
    flush()
    return segments


def _scan_unquoted_operators(statement):
    """Return `(has_compound, has_background, has_redirection, subcommands)` for one statement."""
    has_compound = has_bg = has_redir = False
    subcommands, buf, tokens, idx = [], [], list(_walk_shell(statement)), 0

    def flush():
        part = "".join(buf).strip()
        buf.clear()
        if part:
            subcommands.append(part)

    while idx < len(tokens):
        start, end, state = tokens[idx]
        chunk = statement[start:end]
        if state == "root" and end == start + 1:
            nxt = (statement[tokens[idx + 1][0]:tokens[idx + 1][1]]
                   if idx + 1 < len(tokens) and tokens[idx + 1][2] == "root" else "")
            if (chunk == "&" and nxt == "&") or (chunk == "|" and nxt == "|"):
                has_compound = True
                flush()
                idx += 2
                continue
            if chunk == "|":
                has_compound = True
                flush()
                idx += 1
                continue
            if chunk == "&":
                prev_ch = statement[start - 1] if start > 0 else ""
                next_ch = statement[end] if end < len(statement) else ""
                if prev_ch in (">", "<") or next_ch == ">":
                    has_redir = True
                    buf.append(chunk)
                else:
                    has_bg = has_compound = True
                    flush()
                idx += 1
                continue
            if chunk in (">", "<"):
                has_redir = True
        buf.append(chunk)
        idx += 1
    flush()
    return has_compound, has_bg, has_redir, subcommands


def _extract_cmdsubs(text):
    """Return every `$(...)` inner body found in `text`."""
    bodies, opens = [], []
    for start, end, state in _walk_shell(text):
        if state == "cmdsub_open":
            opens.append(end)
        elif state == "cmdsub_close":
            bodies.append(text[opens.pop():start])
    return bodies


def _parse_set_flags(tokens):
    """Parse `set` flags into `(enables_e, enables_pipefail, disables_strict)`."""
    enables_e = enables_pipefail = disables_strict = False
    i, n = 1, len(tokens)
    while i < n:
        tok = tokens[i]
        if tok in ("--", "-"):
            break
        if tok.startswith(("-", "+")) and len(tok) > 1:
            sign, j = tok[0], 1
            while j < len(tok):
                c = tok[j]
                if c == "e":
                    enables_e = enables_e or (sign == "-")
                    disables_strict = disables_strict or (sign == "+")
                elif c == "o":
                    opt = tok[j + 1:] if j + 1 < len(tok) else (tokens[i + 1] if i + 1 < n else "")
                    if j + 1 == len(tok):
                        i += 1
                    if sign == "-":
                        enables_e = enables_e or (opt == "errexit")
                        enables_pipefail = enables_pipefail or (opt == "pipefail")
                    elif opt in ("errexit", "pipefail", ""):
                        disables_strict = True
                    break
                j += 1
        i += 1
    return enables_e, enables_pipefail, disables_strict


def _parse_script(script):
    """Parse the Bash publisher step into top-level entries, functions, and all statements."""
    cleaned, err = _strip_comments_and_join(script)
    if err is not None:
        return None, err

    raw_lines = [line.strip() for line in cleaned.splitlines() if line.strip()]
    logical_lines, i = [], 0
    while i < len(raw_lines):
        current = raw_lines[i]
        while _ends_with_unquoted_continuation_op(current):
            i += 1
            if i >= len(raw_lines):
                return None, "dangling shell operator at end of publisher step"
            current = f"{current} {raw_lines[i]}"
        logical_lines.append(current)
        i += 1

    segments = []
    for line in logical_lines:
        for seg in _split_line_segments(line):
            while True:
                for kw in ("then", "else", "do"):
                    if seg.startswith(f"{kw} "):
                        segments.append(kw)
                        seg = seg[len(kw) + 1:].strip()
                        break
                else:
                    break
            if seg:
                segments.append(seg)

    top_level, functions, all_statements, stack = [], {}, [], []
    closers = {"fi": "if", "esac": "case", "done": "loop"}

    def scope_tag():
        if not stack:
            return "top"
        return f"func:{stack[0][1]}" if stack[0][0] == "func" else "nested"

    def record_in_func(seg):
        if stack and stack[0][0] == "func":
            stack[0][2]["lines"].append(seg)

    for seg in segments:
        if seg == "}":
            if not stack or stack[-1][0] not in ("func", "brace"):
                return None, "unexpected `}` in publisher step"
            kind, name, meta = stack.pop()
            if kind == "func":
                functions.setdefault(name, []).append((meta["top_index"], meta["lines"]))
            continue
        if seg in closers:
            if not stack or stack[-1][0] != closers[seg]:
                return None, f"unexpected `{seg}` in publisher step"
            stack.pop()
            record_in_func(seg)
            continue

        func_match = FUNC_HEADER_RE.match(seg)
        if func_match:
            fname = func_match.group(1) or func_match.group(2)
            rest = func_match.group(3).strip()
            top_index = len(top_level) if not stack else -1
            if not stack:
                top_level.append(("func", fname))
            if rest == "{":
                stack.append(("func", fname, {"top_index": top_index, "lines": []}))
            elif rest:
                functions.setdefault(fname, []).append((top_index, [rest]))
                all_statements.append((f"func:{fname}", rest))
            else:
                return None, f"malformed function definition `{fname}` in publisher step"
            continue

        if seg == "{":
            if not stack:
                top_level.append(("block", "brace"))
            stack.append(("brace", None, None))
        elif seg.startswith("if "):
            if not stack:
                top_level.append(("block", "if"))
            record_in_func(seg)
            all_statements.append(("nested" if not stack else scope_tag(), seg[3:].strip()))
            stack.append(("if", None, None))
        elif seg.startswith("elif "):
            if not stack or stack[-1][0] != "if":
                return None, "unexpected `elif` in publisher step"
            record_in_func(seg)
            all_statements.append((scope_tag(), seg[5:].strip()))
        elif seg in ("then", "else"):
            if not stack or stack[-1][0] != "if":
                return None, f"unexpected `{seg}` in publisher step"
            record_in_func(seg)
        elif seg.startswith("case ") and seg.endswith(" in"):
            if not stack:
                top_level.append(("block", "case"))
            record_in_func(seg)
            stack.append(("case", None, None))
        elif seg.startswith(("for ", "while ", "until ", "select ")):
            if not stack:
                top_level.append(("block", "loop"))
            record_in_func(seg)
            all_statements.append((scope_tag(), seg.partition(" ")[2].strip()))
            stack.append(("loop", None, None))
        elif seg == "do":
            if not stack or stack[-1][0] != "loop":
                return None, "unexpected `do` in publisher step"
            record_in_func(seg)
        elif not stack:
            top_level.append(("stmt", seg))
            all_statements.append(("top", seg))
        else:
            record_in_func(seg)
            if not (stack[-1][0] == "case" and (seg == ";;" or seg.endswith(")"))):
                all_statements.append((scope_tag(), seg))

    if stack:
        return None, f"unclosed `{stack[-1][0]}` block in publisher step"
    return {"top_level": top_level, "functions": functions, "all_statements": all_statements}, None


def _split_shlex_safe(text):
    try:
        return shlex.split(text)
    except ValueError:
        return None


def _is_standalone_simple(statement):
    """True when `statement` has no compound ops, backgrounding, negation, subshell or redirects."""
    if statement.startswith(("!", "(")):
        return False
    has_compound, has_bg, has_redir, subs = _scan_unquoted_operators(statement)
    return not has_compound and not has_bg and not has_redir and len(subs) == 1


def _validate_curl_command(statement):
    """Confirm `curl` fetches only `$publisher_url` into `$archive` over HTTPS TLS 1.2 with --fail."""
    if not _is_standalone_simple(statement):
        return False, "the curl download must be a standalone command without shell chaining or redirection"
    tokens = _split_shlex_safe(statement)
    if not tokens or tokens[0] != "curl":
        return False, 'the archive must be fetched with `curl`'
    has_fail = has_https = has_tls12 = False
    outputs, positionals, i, n = [], [], 1, len(tokens)
    while i < n:
        tok = tokens[i]
        if tok in CURL_FORBIDDEN_FLAGS or tok.startswith(("--config=", "--url=", "--output-dir=")):
            return False, f"disallowed curl option `{tok}` in publisher download"
        if tok == "--fail":
            has_fail = True
        elif tok == "--tlsv1.2":
            has_tls12 = True
        elif tok == "--proto":
            if i + 1 >= n:
                return False, "missing value for curl --proto"
            has_https = has_https or tokens[i + 1] == "=https"
            i += 1
        elif tok == "--proto==https":
            has_https = True
        elif tok in ("--output", "-o"):
            if i + 1 >= n:
                return False, "missing value for curl --output"
            outputs.append(tokens[i + 1])
            i += 1
        elif tok.startswith("--output="):
            outputs.append(tok.split("=", 1)[1])
        elif tok in CURL_OPTIONS_WITH_VALUE:
            i += 1
        elif tok.startswith("-") and not tok.startswith("--") and len(tok) > 1:
            has_fail = has_fail or ("f" in tok[1:])
            if any(ch in tok[1:] for ch in ("k", "K", "O")):
                return False, f"disallowed curl short option `{tok}` in publisher download"
            if "o" in tok[1:]:
                idx = tok.index("o")
                if idx + 1 < len(tok):
                    outputs.append(tok[idx + 1:])
                elif i + 1 < n:
                    outputs.append(tokens[i + 1])
                    i += 1
        elif not tok.startswith("--"):
            positionals.append(tok)
        i += 1

    if (positionals != ["$publisher_url"] or outputs != ["$archive"]
            or "'$publisher_url'" in statement or "'$archive'" in statement):
        return False, 'the archive must be fetched from "$publisher_url" into "$archive"'
    if not (has_fail and has_https and has_tls12):
        return False, "curl must require `--fail`, `--proto '=https'`, and `--tlsv1.2`"
    return True, None


def _validate_tar_command(statement):
    """Confirm `tar` extracts `mcp-publisher` from `$archive` as a standalone command."""
    if not _is_standalone_simple(statement):
        return False, "mcp-publisher extraction must be a standalone command without shell chaining or redirection"
    tokens = _split_shlex_safe(statement)
    if not tokens or tokens[0] != "tar":
        return False, 'mcp-publisher must be extracted from "$archive"'
    archives, members, has_extract, i, n = [], [], False, 1, len(tokens)
    while i < n:
        tok = tokens[i]
        if i == 1 and not tok.startswith("-") and "x" in tok:
            has_extract = True
            if "f" in tok:
                if i + 1 >= n:
                    return False, 'mcp-publisher must be extracted from "$archive"'
                archives.append(tokens[i + 1])
                i += 1
        elif tok in ("-f", "--file"):
            if i + 1 >= n:
                return False, 'mcp-publisher must be extracted from "$archive"'
            archives.append(tokens[i + 1])
            i += 1
        elif tok.startswith("--file="):
            archives.append(tok.split("=", 1)[1])
        elif tok == "--extract":
            has_extract = True
        elif tok.startswith("-") and not tok.startswith("--"):
            has_extract = has_extract or ("x" in tok[1:])
            if "f" in tok[1:]:
                idx = tok.index("f")
                if idx + 1 < len(tok):
                    archives.append(tok[idx + 1:])
                elif i + 1 < n:
                    archives.append(tokens[i + 1])
                    i += 1
        elif not tok.startswith("--"):
            members.append(tok)
        i += 1
    if not (has_extract and archives == ["$archive"] and members == ["mcp-publisher"]
            and "'$archive'" not in statement):
        return False, 'mcp-publisher must be extracted from "$archive"'
    return True, None


def _validate_trap_command(rest):
    """Confirm `trap` is an EXIT cleanup trap that only removes temp archive files."""
    if len(rest) < 2 or any(sig != "EXIT" for sig in rest[1:]):
        return False, "only `EXIT` traps are permitted in the publisher step"
    action = rest[0].strip()
    if not _is_standalone_simple(action):
        return False, "the EXIT trap may only run a simple cleanup command"
    tokens = _split_shlex_safe(action)
    allowed = {"$archive", "$test_archive"}
    if (not tokens or tokens[0] != "rm"
            or not any(t in ("-f", "--force") for t in tokens[1:])
            or any(t not in ("-f", "--force") and t not in allowed for t in tokens[1:])):
        return False, "the EXIT trap may only run `rm -f` on the temporary archive files"
    return True, None


def _validate_resolve_publisher(body, require):
    """Validate that resolve_publisher maps only the reviewed platforms and fails closed."""
    if not body or body[0] != 'case "$1" in' or body[-1] != "esac":
        require(False, '`resolve_publisher` must consist solely of `case "$1" in ... esac`')
        return
    arms, label, cmds = {}, None, []
    for line in body[1:-1]:
        if label is None:
            if not line.endswith(")"):
                require(False, f"`resolve_publisher` has unexpected statement `{line}` outside a case arm")
                return
            label = line[:-1].strip()
            if label in arms:
                require(False, f"`resolve_publisher` defines duplicate case arm `{label})`")
                return
            cmds = []
        elif line == ";;":
            arms[label] = cmds
            label, cmds = None, []
        else:
            cmds.append(line)
    if label is not None:
        require(False, f"`resolve_publisher` arm `{label})` must terminate with `;;`")
        return

    extra = sorted(set(arms) - (set(PUBLISHER_ARMS) | {"*"}))
    require(not extra, f"`resolve_publisher` must not accept unreviewed platforms ({', '.join(extra)})")
    for uname, (key, asset) in PUBLISHER_ARMS.items():
        arm = arms.get(uname, [])
        expected = {f'publisher_asset="{asset}"', f'publisher_sha256="${key}_sha256"'}
        require(len(arm) == 2 and set(arm) == expected,
                f"the `{uname})` arm must select {asset} and its reviewed {key}_sha256")
    default_arm = arms.get("*")
    if default_arm is None:
        require(False, "`resolve_publisher` must fail closed with a `*)` default arm")
    else:
        assigns_pin = any(
            (m := VAR_ASSIGN_RE.match(cmd)) and m.group(1) in ("publisher_asset", "publisher_sha256")
            for cmd in default_arm
        )
        require(not assigns_pin and bool(default_arm) and NONZERO_EXIT_RE.match(default_arm[-1]) is not None,
                "`resolve_publisher` default `*)` arm must exit/return nonzero without selecting an asset")


def _validate_verify_sha256(body, require):
    """Validate that verify_sha256 hashes its $1 archive with SHA-256 and returns equality."""
    with_decl = ['local archive="$1"', 'local expected_sha256="$2"', "local actual_sha256", VERIFY_HASH]
    without_decl = ['local archive="$1"', 'local expected_sha256="$2"', VERIFY_HASH]
    ok = len(body) >= 4 and body[-1] in VERIFY_EQUALS and body[:-1] in (with_decl, without_decl)
    require(ok,
            "`verify_sha256` must hash its `$1` archive with `shasum -a 256` and end with "
            '`[[ "$actual_sha256" == "$expected_sha256" ]]`')


def _collect_atomic_commands(statement):
    """Yield every atomic command fragment in `statement`, including nested `$(...)` bodies."""
    pending = [statement]
    while pending:
        _, _, _, subs = _scan_unquoted_operators(pending.pop())
        for sub in subs:
            cleaned = sub.lstrip()
            while cleaned.startswith("!"):
                cleaned = cleaned[1:].lstrip()
            if cleaned.startswith("(") and cleaned.endswith(")"):
                pending.append(cleaned[1:-1].strip())
                continue
            yield cleaned
            for inner in _extract_cmdsubs(cleaned):
                pending.extend(_split_line_segments(inner))


def _scan_statements(all_statements, require):
    """Audit every statement for unsafe builtins, env/var mutations, curl, tar and resolver calls."""
    var_assignments = {name: [] for name in PROTECTED_VARS}
    curl_occurrences, tar_occurrences, resolve_calls = [], [], []
    for scope_tag, stmt in all_statements:
        _, has_bg, _, _ = _scan_unquoted_operators(stmt)
        if has_bg:
            require(False, "background commands (`&`) are not permitted in the publisher step")
        for match in PARAM_ASSIGN_RE.finditer(stmt):
            if match.group(1) in PROTECTED_VARS:
                require(False, f"parameter-expansion assignment to `{match.group(1)}` is not permitted")
        for atomic in _collect_atomic_commands(stmt):
            tokens = _split_shlex_safe(atomic)
            if tokens is None:
                require(False, f"unparseable shell command `{atomic}`")
                continue
            idx = 0
            while idx < len(tokens) and (m := VAR_ASSIGN_RE.match(tokens[idx])):
                vname = m.group(1)
                if vname == "PATH":
                    require(False, "modifying `PATH` is not permitted in the publisher step")
                if vname in var_assignments:
                    var_assignments[vname].append((scope_tag, atomic))
                idx += 1
            if idx >= len(tokens):
                continue
            cmd, rest = tokens[idx], tokens[idx + 1:]
            if "$" in cmd:
                require(False, "indirect command names via shell expansion are not permitted")
                continue
            if cmd in ASSIGNMENT_PREFIXES:
                for arg in rest:
                    if arg.startswith("-"):
                        continue
                    m = VAR_ASSIGN_RE.match(arg)
                    vname = m.group(1) if m else arg
                    if vname == "PATH":
                        require(False, "modifying `PATH` is not permitted in the publisher step")
                    if vname in var_assignments and m is not None:
                        var_assignments[vname].append((scope_tag, atomic))
            elif cmd in FORBIDDEN_COMMANDS:
                require(False, f"shell builtin `{cmd}` is not permitted in the publisher step")
            elif cmd == "printf" and "-v" in rest:
                require(False, "`printf -v` is not permitted in the publisher step")
            elif cmd == "trap":
                trap_ok, trap_problem = _validate_trap_command(rest)
                require(trap_ok, trap_problem)
            elif cmd == "set":
                _, _, disables_strict = _parse_set_flags(tokens[idx:])
                if disables_strict:
                    require(False, "disabling `errexit` or `pipefail` (`set +e` / `set +o`) is not permitted")
            elif cmd == "curl":
                curl_occurrences.append((scope_tag, stmt))
            elif cmd == "tar":
                tar_occurrences.append((scope_tag, stmt))
            elif cmd == "resolve_publisher":
                resolve_calls.append((scope_tag, stmt))
    return var_assignments, curl_occurrences, tar_occurrences, resolve_calls


def check_publisher_pin(relative, document):
    """Return the errors of the smoke step's MCP publisher pin; none when it holds."""
    smoke = document["jobs"].get("smoke")
    steps = smoke.get("steps") if isinstance(smoke, dict) else None
    matches = ([item for item in steps if isinstance(item, dict) and item.get("name") == PUBLISHER_STEP]
               if isinstance(steps, list) else [])
    if len(matches) != 1 or not isinstance(matches[0].get("run"), str):
        return [f"{relative}: job smoke needs a step named `{PUBLISHER_STEP}` with a run "
                "script; the MCP publisher is downloaded only there"]
    step, script, errors = matches[0], matches[0]["run"], []

    def require(ok, problem):
        if not ok:
            errors.append(f"{relative}: {PUBLISHER_STEP}: {problem}")

    for job_name, job in document["jobs"].items():
        if not isinstance(job, dict) or not isinstance(job.get("steps"), list):
            continue
        for other in job["steps"]:
            if other is not step and isinstance(other, dict):
                other_run = other.get("run")
                if isinstance(other_run, str) and OTHER_STEP_DOWNLOAD_RE.search(other_run):
                    other_name = other.get("name") or "(unnamed step)"
                    errors.append(
                        f"{relative}: job {job_name} step `{other_name}` must not download or "
                        f"extract mcp-publisher outside `{PUBLISHER_STEP}`"
                    )

    require(step.get("shell") == "bash", "the publisher step must set `shell: bash`")
    require("${{" not in script, "GitHub expressions in the publisher run script are not permitted")
    for env_owner, container in (("workflow", document), ("job smoke", smoke), ("step", step)):
        env_map = container.get("env") if isinstance(container, dict) else None
        if isinstance(env_map, dict):
            bad_env = sorted(key for key in env_map if key in FORBIDDEN_ENV_KEYS)
            require(not bad_env, f"{env_owner} env must not override {', '.join(bad_env)}")

    parsed, parse_error = _parse_script(script)
    if parse_error is not None:
        require(False, parse_error)
        return errors

    top_level, functions = parsed["top_level"], parsed["functions"]
    extra_funcs = sorted(set(functions) - {"resolve_publisher", "verify_sha256"})
    require(not extra_funcs, f"unexpected shell function definition(s): {', '.join(extra_funcs)}")
    for required_fn in ("resolve_publisher", "verify_sha256"):
        defs = functions.get(required_fn, [])
        require(len(defs) == 1 and defs[0][0] >= 0, f"`{required_fn}` must be defined once at top level")
    if len(functions.get("resolve_publisher", [])) == 1:
        _validate_resolve_publisher(functions["resolve_publisher"][0][1], require)
    if len(functions.get("verify_sha256", [])) == 1:
        _validate_verify_sha256(functions["verify_sha256"][0][1], require)

    var_assignments, curl_occurrences, tar_occurrences, resolve_calls = _scan_statements(
        parsed["all_statements"], require
    )

    def find_top_stmt(predicate):
        return [i for i, (k, t) in enumerate(top_level)
                if k == "stmt" and predicate(t) and _is_standalone_simple(t)]

    pins = {"publisher_version": PUBLISHER_VERSION,
            **{f"{key}_sha256": digest for key, digest in PUBLISHER_DIGESTS.items()}}
    pin_indices = {}
    for name, value in pins.items():
        expected = f'{name}="{value}"'
        hits = find_top_stmt(lambda t, e=expected: t == e)
        require(len(var_assignments[name]) == 1 and len(hits) == 1,
                f'`{name}` must be assigned once, to the reviewed value "{value}"')
        if hits:
            pin_indices[name] = hits[0]

    for derived in ("publisher_asset", "publisher_sha256"):
        outside = [a for sc, a in var_assignments[derived] if sc != "func:resolve_publisher"]
        require(not outside, f"`{derived}` must only be assigned inside `resolve_publisher`")

    url_hits = find_top_stmt(lambda t: t == PUBLISHER_URL)
    require(len(var_assignments["publisher_url"]) == 1 and len(url_hits) == 1,
            "the download URL must be built from `publisher_version` and `publisher_asset`")
    url_idx = url_hits[0] if len(url_hits) == 1 else None

    archive_outside = [a for sc, a in var_assignments["archive"] if sc != "func:verify_sha256"]
    archive_hits = find_top_stmt(lambda t: ARCHIVE_MKTEMP_RE.match(t) is not None)
    require(len(archive_outside) == 1 and len(archive_hits) == 1,
            "`archive` must be assigned once at top level via `mktemp`")
    archive_idx = archive_hits[0] if len(archive_hits) == 1 else None

    resolve_hits = find_top_stmt(lambda t: t == RESOLVE_CALL)
    top_resolve_calls = [s for sc, s in resolve_calls if sc == "top"]
    require(len(resolve_hits) == 1 and len(top_resolve_calls) == 1,
            f"the platform pin must be resolved once at top level with `{RESOLVE_CALL}`")
    resolve_idx = resolve_hits[0] if len(resolve_hits) == 1 else None

    download_idx = None
    if len(curl_occurrences) != 1 or curl_occurrences[0][0] != "top":
        require(False, 'the archive must be fetched from "$publisher_url" into "$archive"')
    else:
        curl_stmt = curl_occurrences[0][1]
        ok, problem = _validate_curl_command(curl_stmt)
        require(ok, problem or 'the archive must be fetched from "$publisher_url" into "$archive"')
        if ok:
            download_idx = next((i for i, (k, t) in enumerate(top_level) if k == "stmt" and t == curl_stmt), None)

    verify_hits = find_top_stmt(lambda t: t == VERIFY)
    require(len(verify_hits) == 1, f"the download must be checked with `{VERIFY}`")
    verify_idx = verify_hits[0] if len(verify_hits) == 1 else None

    extract_idx = None
    if len(tar_occurrences) != 1 or tar_occurrences[0][0] != "top":
        require(False, 'mcp-publisher must be extracted from "$archive"')
    else:
        tar_stmt = tar_occurrences[0][1]
        ok, problem = _validate_tar_command(tar_stmt)
        require(ok, problem or 'mcp-publisher must be extracted from "$archive"')
        if ok:
            extract_idx = next((i for i, (k, t) in enumerate(top_level) if k == "stmt" and t == tar_stmt), None)

    strict_cutoff = min(
        [idx for idx in (resolve_idx, url_idx, download_idx, verify_idx, extract_idx) if idx is not None],
        default=len(top_level),
    )
    has_errexit = has_pipefail = False
    for i, (kind, text) in enumerate(top_level[:strict_cutoff]):
        if kind == "stmt" and _is_standalone_simple(text):
            tokens = _split_shlex_safe(text)
            if tokens and tokens[0] == "set":
                e_on, pf_on, _ = _parse_set_flags(tokens)
                has_errexit, has_pipefail = has_errexit or e_on, has_pipefail or pf_on
    require(has_errexit and has_pipefail,
            "strict shell mode (`set -e` / `errexit` and `pipefail`) must be enabled before resolving and verifying")

    if resolve_idx is not None:
        for name, p_idx in pin_indices.items():
            require(p_idx < resolve_idx, f"`{name}` must be assigned before `{RESOLVE_CALL}`")
        if len(functions.get("resolve_publisher", [])) == 1:
            require(functions["resolve_publisher"][0][0] < resolve_idx,
                    f"`resolve_publisher` must be defined before `{RESOLVE_CALL}`")
    if resolve_idx is not None and url_idx is not None:
        require(url_idx > resolve_idx, "the download URL must be built after resolving the platform pin")
        if url_idx > resolve_idx:
            require(url_idx == resolve_idx + 1,
                    "no command may run between resolving the platform pin and building `publisher_url`")
    if url_idx is not None and download_idx is not None:
        require(download_idx > url_idx, "the archive must be downloaded after `publisher_url` is built")
        if download_idx > url_idx:
            require(download_idx == url_idx + 1,
                    "no command may run between building `publisher_url` and downloading the archive")
    if archive_idx is not None and download_idx is not None:
        require(archive_idx < download_idx, "`archive` must be created before downloading")
    if verify_idx is not None and len(functions.get("verify_sha256", [])) == 1:
        require(functions["verify_sha256"][0][0] < verify_idx,
                "`verify_sha256` must be defined before verifying the archive")
    if verify_idx is not None and download_idx is not None:
        require(verify_idx > download_idx, "the archive must be verified after it is downloaded")
        if verify_idx > download_idx:
            require(verify_idx == download_idx + 1,
                    'no command may run between downloading and verifying "$archive"')
    if verify_idx is not None and extract_idx is not None:
        require(extract_idx > verify_idx,
                "the archive must not be extracted before the digest check has passed")
        if extract_idx > verify_idx:
            require(extract_idx == verify_idx + 1,
                    'no command may run between verifying and extracting "$archive"')
    if extract_idx is not None and (verify_idx is None or extract_idx > verify_idx):
        for kind, text in top_level[extract_idx + 1:]:
            require(kind == "stmt" and text in ALLOWED_TRAILING and _is_standalone_simple(text),
                    "only `chmod 755 mcp-publisher` may follow archive extraction in the publisher step")
    return errors


def main() -> int:
    try:
        import yaml
    except ImportError:
        if os.environ.get("GITHUB_ACTIONS") == "true":
            print("check-workflow-yaml: PyYAML is required in CI (python3 -m pip install pyyaml)",
                  file=sys.stderr)
            return 1
        print("check-workflow-yaml: PyYAML not installed; skipping workflow parse "
              "(install: python3 -m pip install pyyaml)", file=sys.stderr)
        return 0

    workflows = sorted(
        path for pattern in ("*.yml", "*.yaml") for path in WORKFLOWS.glob(pattern)
    )
    errors = []
    for path in workflows:
        relative = path.relative_to(ROOT)
        try:
            document = yaml.safe_load(path.read_text(encoding="utf-8"))
        except yaml.YAMLError as error:
            mark = getattr(error, "problem_mark", None)
            location = f"{relative}:{mark.line + 1}" if mark is not None else str(relative)
            problem = getattr(error, "problem", None) or str(error)
            errors.append(f"{location}: invalid YAML: {problem}")
            continue
        if not isinstance(document, dict) or not isinstance(document.get("jobs"), dict):
            errors.append(f"{relative}: a workflow must be a mapping with a `jobs` mapping")
            continue
        if path.name == SMOKE_WORKFLOW:
            errors.extend(check_publisher_pin(relative, document))
        # Tag-derived metadata must enter Bash as environment data. GitHub
        # expressions in script source are substituted before Bash parses it.
        jobs = document["jobs"]
        if "bump-homebrew-tap" not in jobs:
            continue
        tap = jobs["bump-homebrew-tap"]
        if not isinstance(tap, dict):
            errors.append(f"{relative}: bump-homebrew-tap must be a mapping")
            continue
        steps = tap.get("steps", [])
        if not isinstance(steps, list):
            errors.append(f"{relative}: bump-homebrew-tap steps must be a sequence")
            continue
        for index, step in enumerate(steps, start=1):
            if not isinstance(step, dict):
                errors.append(f"{relative}: bump-homebrew-tap step {index} must be a mapping")
                continue
            run = step.get("run", "")
            if isinstance(run, str) and "${{" in run:
                errors.append(
                    f"{relative}: bump-homebrew-tap step {index}: GitHub expressions "
                    "in run scripts allow shell injection; pass values through env instead"
                )

    for error in errors:
        print(f"check-workflow-yaml: {error}", file=sys.stderr)
    if errors:
        return 1
    print(f"check-workflow-yaml: {len(workflows)} workflow files parsed")
    return 0


if __name__ == "__main__":
    sys.exit(main())

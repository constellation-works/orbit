use std::path::{Path, PathBuf};

/// Dashboard asset root: `crates/orbit-web/assets/dashboard`.
fn dashboard_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/dashboard")
}

fn read_dashboard_file(path: &Path) -> String {
    std::fs::read_to_string(path)
        .unwrap_or_else(|error| panic!("dashboard test cannot read {}: {error}", path.display()))
}

fn collect_js_sources(dir: &Path, prefix: &str, sources: &mut Vec<(String, String)>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("dashboard test cannot list {prefix}/: {error}"))
        .map(|entry| {
            entry
                .unwrap_or_else(|error| {
                    panic!("dashboard test cannot read {prefix}/ entry: {error}")
                })
                .path()
        })
        .collect();
    entries.sort();
    for path in entries {
        let name = format!(
            "{prefix}/{}",
            path.file_name()
                .expect("js entry has a name")
                .to_string_lossy()
        );
        if path.is_dir() {
            collect_js_sources(&path, &name, sources);
        } else if path.extension().is_some_and(|ext| ext == "js") {
            sources.push((name, read_dashboard_file(&path)));
        }
    }
}

fn first_party_dashboard_sources_from(dashboard: &Path) -> Vec<(String, String)> {
    let mut sources = vec![(
        "app.js".to_owned(),
        read_dashboard_file(&dashboard.join("app.js")),
    )];
    collect_js_sources(&dashboard.join("js"), "js", &mut sources);
    sources
}

/// First-party dashboard modules (`app.js` plus `js/**/*.js`) as
/// `(dashboard-relative name, source)`. Vendor bundles are third-party
/// (`marked`, `purify`) and out of scope: the real server serves them as
/// opaque scripts, never as relative ES-module imports.
fn first_party_dashboard_sources() -> Vec<(String, String)> {
    first_party_dashboard_sources_from(&dashboard_dir())
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'$'
}

fn starts_word_at(bytes: &[u8], at: usize, word: &[u8]) -> bool {
    bytes.len() >= at + word.len()
        && bytes[at..at + word.len()] == *word
        && (at == 0 || !is_word_byte(bytes[at - 1]))
        && (at + word.len() == bytes.len() || !is_word_byte(bytes[at + word.len()]))
}

// A slash after a simple operand is division. Other contexts can begin a
// regexp, including a slash after a control statement's closing parenthesis.
fn follows_simple_operand(bytes: &[u8], at: usize) -> bool {
    let mut end = at;
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        if matches!(bytes[end - 1], b'\n' | b'\r') {
            return false;
        }
        end -= 1;
    }
    if end == 0 {
        return false;
    }
    if bytes[end - 1] == b')' {
        // A simple named call with one identifier argument is an operand.
        let mut open = end - 1;
        while open > 0 && is_word_byte(bytes[open - 1]) {
            open -= 1;
        }
        if open == end - 1 || open <= 1 || bytes[open - 1] != b'(' {
            return false;
        }
        end = open - 1;
    }
    if is_word_byte(bytes[end - 1]) {
        let mut start = end;
        while start > 0 && is_word_byte(bytes[start - 1]) {
            start -= 1;
        }
        return !matches!(
            &bytes[start..end],
            b"return"
                | b"throw"
                | b"case"
                | b"delete"
                | b"void"
                | b"typeof"
                | b"new"
                | b"in"
                | b"instanceof"
                | b"yield"
                | b"await"
                | b"else"
                | b"do"
                | b"if"
                | b"while"
                | b"for"
                | b"switch"
                | b"with"
                | b"catch"
                | b"break"
                | b"continue"
                | b"debugger"
                | b"of"
                | b"var"
                | b"let"
                | b"const"
                | b"function"
                | b"class"
                | b"extends"
                | b"export"
                | b"import"
                | b"default"
                | b"try"
                | b"finally"
        );
    }
    false
}

/// Locate ordinary, closed JavaScript strings that are outside templates.
/// Anything harder to classify stays visible to the raw-call scanner.
fn inert_string_ranges(bytes: &[u8]) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    // Each entry is a template; Some(depth) means its ${...} expression.
    let mut templates: Vec<Option<usize>> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if templates.last() == Some(&None) {
            match bytes[i] {
                b'\\' => i = (i + 2).min(bytes.len()),
                b'`' => {
                    templates.pop();
                    i += 1;
                }
                b'$' if bytes.get(i + 1) == Some(&b'{') => {
                    if let Some(template) = templates.last_mut() {
                        *template = Some(1);
                    }
                    i += 2;
                }
                _ => i += 1,
            }
            continue;
        }
        match bytes[i] {
            b'\'' | b'"' => {
                let start = i;
                let quote = bytes[i];
                let mut escaped = false;
                i += 1;
                while i < bytes.len() && bytes[i] != quote && bytes[i] != b'\n' && bytes[i] != b'\r'
                {
                    if bytes[i] == b'\\' {
                        escaped = true;
                        i += 1;
                        if i == bytes.len() || matches!(bytes[i], b'\n' | b'\r') {
                            break;
                        }
                    }
                    i += 1;
                }
                if i == bytes.len() || bytes[i] != quote {
                    // An invalid string makes subsequent lexical context uncertain.
                    break;
                }
                i += 1;
                if templates.is_empty() && !escaped {
                    ranges.push(start..i);
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                i += 2;
                while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r') {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i + 1 < bytes.len() && &bytes[i..i + 2] != b"*/" {
                    i += 1;
                }
                if i + 1 >= bytes.len() {
                    break;
                }
                i += 2;
            }
            b'/' => {
                if follows_simple_operand(bytes, i) {
                    i += 1;
                    continue;
                }
                // Slash may start a regexp or be division. Do not use quotes on
                // this line as evidence; a possible multiline delimiter makes
                // all later context uncertain too.
                let end = bytes[i..]
                    .iter()
                    .position(|b| matches!(b, b'\n' | b'\r'))
                    .map_or(bytes.len(), |n| i + n);
                let rest = &bytes[i + 1..end];
                if rest.contains(&b'`')
                    || rest.windows(2).any(|pair| pair == b"/*")
                    || (!templates.is_empty() && (rest.contains(&b'{') || rest.contains(&b'}')))
                {
                    break;
                }
                // Without a closing regexp delimiter this could be malformed
                // input; do not infer string boundaries on later lines.
                let mut escaped = false;
                let mut class = false;
                let mut closed = false;
                for &byte in rest {
                    if escaped {
                        escaped = false;
                    } else {
                        match byte {
                            b'\\' => escaped = true,
                            b'[' => class = true,
                            b']' => class = false,
                            b'/' if !class => {
                                closed = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                }
                if !closed || rest.last() == Some(&b'\\') {
                    break;
                }
                i = end;
            }
            b'`' => {
                templates.push(None);
                i += 1;
            }
            b'{' if matches!(templates.last(), Some(Some(_))) => {
                if let Some(Some(depth)) = templates.last_mut() {
                    *depth += 1;
                }
                i += 1;
            }
            b'}' if matches!(templates.last(), Some(Some(_))) => {
                if let Some(Some(depth)) = templates.last_mut() {
                    *depth -= 1;
                    if *depth == 0
                        && let Some(template) = templates.last_mut()
                    {
                        *template = None;
                    }
                }
                i += 1;
            }
            _ => i += 1,
        }
    }
    ranges
}

/// True when `source` invokes the raw `marked` parser instead of the
/// sanitizing wrapper: a direct `marked(…)` call or a method call
/// `marked.parse(…)` / `marked.parseInline(…)`. Word-boundary matching keeps
/// helpers like `markedRuntime(` and the wrapper's own indirect dispatch
/// `marked[methodName](…)` from matching.
fn calls_raw_marked(source: &str) -> bool {
    let bytes = source.as_bytes();
    let inert = inert_string_ranges(bytes);
    let mut ranges = inert.iter().peekable();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(range) = ranges.peek()
            && range.start == i
        {
            i = range.end;
            ranges.next();
            continue;
        }
        if starts_word_at(bytes, i, b"marked") {
            let mut j = i + b"marked".len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'(' {
                return true;
            }
            if j < bytes.len() && bytes[j] == b'.' {
                let mut k = j + 1;
                while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                    k += 1;
                }
                let method_len = if k + 11 <= bytes.len() && &bytes[k..k + 11] == b"parseInline" {
                    11
                } else if k + 5 <= bytes.len() && &bytes[k..k + 5] == b"parse" {
                    5
                } else {
                    0
                };
                if method_len > 0
                    && (k + method_len == bytes.len() || !is_word_byte(bytes[k + method_len]))
                {
                    let mut m = k + method_len;
                    while m < bytes.len() && bytes[m].is_ascii_whitespace() {
                        m += 1;
                    }
                    if m < bytes.len() && bytes[m] == b'(' {
                        return true;
                    }
                }
            }
        }
        i += 1;
    }
    false
}

#[test]
fn dashboard_markdown_call_sites_use_sanitizing_wrapper() {
    let sources = first_party_dashboard_sources();
    let by_name = |wanted: &str| {
        sources
            .iter()
            .find(|(name, _)| name == wanted)
            .unwrap_or_else(|| panic!("dashboard test cannot find {wanted}"))
            .1
            .as_str()
    };
    assert!(
        by_name("js/markdown.js").contains("purifier.sanitize("),
        "markdown wrapper must sanitize rendered HTML before DOM insertion"
    );
    for (name, source) in &sources {
        assert!(
            !calls_raw_marked(source),
            "{name} must not bypass the sanitizing markdown wrapper (raw marked output is unsanitized HTML: use renderMarkdown(...) instead of marked(...)/marked.parse(...))"
        );
    }
    for wanted in ["js/task-fields.js", "js/task-actions.js", "js/plugins.js"] {
        assert!(
            by_name(wanted).contains("renderMarkdown("),
            "{wanted} must call the sanitizing markdown wrapper renderMarkdown("
        );
    }
    assert!(
        !by_name("js/plugins.js").contains("innerHTML = source"),
        "plugin source must not be assigned as raw innerHTML"
    );
    // Negative check: confirm the recursive walker catches a planted raw
    // `marked` call placed inside a `js/` subdirectory.
    let planted = tempfile::tempdir().expect("create temp dashboard fixture");
    let nested = planted.path().join("js/shared");
    std::fs::create_dir_all(&nested).expect("create nested js/shared dir");
    std::fs::write(planted.path().join("app.js"), "").expect("write fixture app.js");
    std::fs::write(nested.join("planted.js"), "export const x = marked(src);\n")
        .expect("write fixture planted.js");
    let fixture_sources = first_party_dashboard_sources_from(planted.path());
    let planted_entry = fixture_sources
        .iter()
        .find(|(name, _)| name == "js/shared/planted.js")
        .expect("walker must recurse into js/ subdirectories");
    assert!(
        calls_raw_marked(&planted_entry.1),
        "walker must flag a raw marked() call inside a js/ subdirectory"
    );
}

#[test]
fn dashboard_task_create_keeps_uncertain_submission_on_retry_authorization_refusal() {
    let sources = first_party_dashboard_sources();
    let source = sources
        .iter()
        .find(|(name, _)| name == "js/task-create.js")
        .unwrap_or_else(|| panic!("dashboard test cannot find js/task-create.js"))
        .1
        .as_str();
    // Structural safety guard for the idempotent-recovery path: discarding
    // an uncertain submission on a retry-time 401/403/404 loses its only
    // request_id copy and a fresh submission then creates a duplicate.
    assert!(
        source.contains("const wasUncertain = submission.uncertain;"),
        "task-create must snapshot whether the submission was already uncertain before marking it uncertain for this attempt"
    );
    assert!(
        source.contains("!(wasUncertain && [401, 403, 404].includes(response.status))"),
        "task-create must keep an uncertain submission on a retry-time 401/403/404 refusal (the server authorizes before the idempotent request_id lookup, so the refusal proves nothing about an earlier commit)"
    );
    assert!(
        source.contains("[400, 401, 403, 404, 405, 413, 415, 422].includes(response.status)"),
        "task-create must still clear the saved submission for a first-attempt or body-definitive refusal (e.g. 413/415), as intended by the plain-text framework-refusal handling"
    );
}

//! Line-oriented pull request body field validation (`pr.required_fields`).
//!
//! Validates rendered pull request bodies for configured `Key: value` lines
//! outside HTML comments and fenced code blocks, rejecting empty and
//! placeholder values.

/// Delimiter run that opened a CommonMark fenced code block.
#[derive(Clone, Copy)]
struct MarkdownFence {
    marker: char,
    len: usize,
}

/// Return the configured required field keys (preserving configured order and
/// spelling) that are missing, empty, commented out, inside fenced code, or
/// placeholder-only in `body`.
///
/// Each visible line outside HTML comments (`<!-- ... -->`) and fenced code
/// blocks matches at most one plain field key at the start of the line (`Key: value`).
/// Combining multiple keys on one line satisfies only the leading key.
pub fn missing_required_pr_fields(body: &str, required_fields: &[String]) -> Vec<String> {
    if required_fields.is_empty() {
        return Vec::new();
    }
    let visible = strip_html_comments(body);
    let mut open_fence = None;
    let mut satisfied = Vec::new();
    for line in visible.lines() {
        if let Some(fence) = open_fence {
            if closes_fence(line, fence) {
                open_fence = None;
            }
            continue;
        }
        if let Some(fence) = opens_fence(line) {
            open_fence = Some(fence);
            continue;
        }
        // Compare the literal key before the first colon. Markdown bullets
        // and emphasis are part of that key to a line-oriented checker.
        if let Some((key, value)) = line.split_once(':')
            && !is_placeholder_field_value(value)
        {
            satisfied.push(key.trim().to_ascii_lowercase());
        }
    }
    required_fields
        .iter()
        .filter(|field| {
            let needle = field.trim().to_ascii_lowercase();
            !satisfied.iter().any(|found| found == &needle)
        })
        .cloned()
        .collect()
}

/// Remove whole comments before splitting lines. Newlines inside a comment
/// cannot turn a second key on the same visible line into another field.
fn strip_html_comments(mut body: &str) -> String {
    let mut visible = String::with_capacity(body.len());
    while let Some((prefix, comment)) = body.split_once("<!--") {
        visible.push_str(prefix);
        let Some((_, rest)) = comment.split_once("-->") else {
            return visible;
        };
        body = rest;
    }
    visible.push_str(body);
    visible
}

fn opens_fence(line: &str) -> Option<MarkdownFence> {
    let (fence, info) = fence_run(line)?;
    (fence.marker != '`' || !info.contains('`')).then_some(fence)
}

fn closes_fence(line: &str, open: MarkdownFence) -> bool {
    fence_run(line).is_some_and(|(fence, info)| {
        fence.marker == open.marker && fence.len >= open.len && info.trim().is_empty()
    })
}

fn fence_run(line: &str) -> Option<(MarkdownFence, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let marker = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'))?;
    let len = trimmed.chars().take_while(|c| *c == marker).count();
    (len >= 3).then(|| (MarkdownFence { marker, len }, &trimmed[len..]))
}

fn unwrap_inline_markdown(mut value: &str) -> &str {
    loop {
        let trimmed = value.trim();
        let mut unwrapped = None;
        for marker in ["**", "__", "*", "_", "`"] {
            if trimmed.len() > 2 * marker.len()
                && trimmed.starts_with(marker)
                && trimmed.ends_with(marker)
            {
                unwrapped = Some(&trimmed[marker.len()..trimmed.len() - marker.len()]);
                break;
            }
        }
        match unwrapped {
            Some(next) => value = next,
            None => return trimmed,
        }
    }
}

/// Whether `raw` is empty, punctuation-only, a bracketed template placeholder,
/// or a standard placeholder token.
fn is_placeholder_field_value(raw: &str) -> bool {
    let unwrapped = unwrap_inline_markdown(raw);
    if unwrapped.is_empty() {
        return true;
    }
    if (unwrapped.starts_with('<')
        && unwrapped.ends_with('>')
        && !unwrapped[1..unwrapped.len() - 1].contains(['<', '>']))
        || (unwrapped.starts_with('[')
            && unwrapped.ends_with(']')
            && !unwrapped[1..unwrapped.len() - 1].contains(['[', ']']))
        || (unwrapped.starts_with("{{")
            && unwrapped.ends_with("}}")
            && !unwrapped[2..unwrapped.len() - 2].contains(['{', '}']))
        || (unwrapped.starts_with('{')
            && unwrapped.ends_with('}')
            && !unwrapped[1..unwrapped.len() - 1].contains(['{', '}']))
    {
        return true;
    }
    if !unwrapped.chars().any(char::is_alphanumeric) {
        return true;
    }
    let normalized = unwrapped
        .trim_end_matches(['.', '!', '?', ':', ';'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    matches!(
        normalized.as_str(),
        "todo"
            | "tbd"
            | "tba"
            | "fixme"
            | "wip"
            | "xxx"
            | "placeholder"
            | "pending"
            | "none"
            | "n/a"
            | "na"
            | "not reported"
            | "not provided"
            | "not applicable"
            | "not run"
            | "unset"
            | "empty"
            | "missing"
            | "unfilled"
            | "fill me"
            | "fill in"
            | "to be determined"
            | "to be added"
            | "to be filled"
            | "coming soon"
    ) || normalized.starts_with("todo:")
        || normalized.starts_with("tbd:")
        || normalized.starts_with("fixme:")
        || normalized.starts_with("placeholder:")
}

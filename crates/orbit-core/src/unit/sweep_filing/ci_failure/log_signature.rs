//! Failed-step log analysis for CI failure filing: the bounded description
//! excerpt, compiler-cause and legacy signatures, and the distinctive anchors
//! a repair brief can quote. Line classification and the normalized error
//! signature belong to CI collection (`orbit_engine::ci_log_signature`), which
//! compares the same identity to decide whether a red run reproduced.

use orbit_engine::ci_log_signature::{
    ERROR_MARKERS, LineKind, diagnostic_anchor, is_error_marker_line, is_generic_trailer,
    is_run_command_payload, legacy_temp_name_normalize_signature, log_payload,
};
use orbit_tools::github_cli::strip_ansi_sequences;
use orbit_types::workflow::{CiEvidenceError, CiEvidenceSnapshot};
use std::collections::BTreeSet;

use super::evidence::CapturedFailure;
use super::fields::{scalar_text, truncate_bytes};

pub(super) use orbit_engine::ci_log_signature::{
    classify_log_lines, error_signature, is_libtest_stdout_header,
    legacy_temp_name_error_signature, signature_payload,
};

pub(super) struct FailedStepExcerpt {
    pub(super) body: String,
    pub(super) has_anchor: bool,
    pub(super) complete: bool,
}

/// Distinctive diagnostic lines a manual repair brief can quote without
/// generated `workflow` / `failing job` / `failing step` labels.
pub(super) fn specific_error_anchors(log: &str, signature: &str) -> Vec<String> {
    let mut anchors: Vec<String> = Vec::new();
    let mut push = |value: &str| {
        let Some(normalized) = specific_error_text(value) else {
            return;
        };
        if !anchors
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&normalized))
        {
            anchors.push(normalized);
        }
    };
    push(signature);
    for (kind, line) in classify_log_lines(log) {
        if !matches!(
            kind,
            LineKind::CompilerDiagnostic
                | LineKind::ConcreteDiagnostic
                | LineKind::ErrorAnnotated
                | LineKind::LabelledDiagnostic
                | LineKind::Marker
                | LineKind::Content
        ) {
            continue;
        }
        push(&strip_ansi_sequences(log_payload(line)));
    }
    anchors
}

fn specific_error_text(value: &str) -> Option<String> {
    let trimmed = value
        .trim()
        .trim_start_matches(|character: char| {
            character == '-' || character == '*' || character.is_whitespace()
        })
        .trim();
    if trimmed.chars().count() < 16 || trimmed.chars().count() > 180 {
        return None;
    }
    let lowered = trimmed.to_ascii_lowercase();
    if is_generic_trailer(&lowered)
        || is_run_command_payload(&lowered)
        || lowered.starts_with("[command]")
        || (lowered.contains("added ") && lowered.contains("packages"))
        || lowered.contains("looking for funding")
        || lowered.contains("found 0 vulnerabilities")
        || lowered.contains("wrangler installed")
        || lowered.contains("logs were written")
    {
        return None;
    }
    let diagnostic = is_error_marker_line(&lowered)
        || lowered.contains("missing")
        || lowered.contains("not found")
        || lowered.contains("cannot")
        || lowered.contains("invalid")
        || lowered.contains("expected")
        || lowered.contains("required");
    diagnostic.then(|| trimmed.to_string())
}

pub(super) fn specific_command_from_log(log: &str) -> Option<String> {
    let mut best = None;
    for (kind, line) in classify_log_lines(log) {
        let payload = log_payload(line);
        let raw = if kind == LineKind::RunCommand {
            prefixed_body(payload, "##[group]run ")
        } else {
            prefixed_body(payload, "[command]")
        };
        let Some(raw) = raw else {
            continue;
        };
        if let Some(stable) = stabilize_command(raw) {
            best = Some(stable);
        }
    }
    best
}

/// The command text after a lowercase `prefix`, matched case-insensitively and
/// sliced from the original payload.
fn prefixed_body<'a>(payload: &'a str, prefix: &str) -> Option<&'a str> {
    let trimmed = payload.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower
        .starts_with(prefix)
        .then(|| trimmed.get(prefix.len()..).unwrap_or_default().trim())
        .filter(|body| !body.is_empty())
}

fn stabilize_command(raw: &str) -> Option<String> {
    let mut tokens = raw.split_whitespace().collect::<Vec<_>>();
    if tokens
        .first()
        .is_some_and(|token| token.eq_ignore_ascii_case("[command]"))
    {
        tokens.remove(0);
    }
    while tokens
        .first()
        .is_some_and(|token| is_javascript_runtime_token(token))
    {
        tokens.remove(0);
        if tokens.first().is_some_and(|token| {
            matches!(*token, "--no-install" | "--yes" | "-y" | "--prefer-offline")
        }) {
            tokens.remove(0);
        }
    }
    if tokens.is_empty() || is_install_invocation(&tokens) {
        return None;
    }
    let mut kept = Vec::new();
    let mut skip_value = false;
    for token in tokens {
        if skip_value {
            skip_value = false;
            continue;
        }
        if is_volatile_command_flag(token) {
            if !token.contains('=') {
                skip_value = true;
            }
            continue;
        }
        kept.push(token);
    }
    if is_generic_command(&kept) {
        return None;
    }
    Some(kept.join(" "))
}

fn is_javascript_runtime_token(token: &str) -> bool {
    let base = token
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(token)
        .to_ascii_lowercase();
    matches!(base.as_str(), "npx" | "npm" | "node" | "yarn" | "pnpm")
}

fn is_install_invocation(tokens: &[&str]) -> bool {
    matches!(
        tokens
            .first()
            .map(|token| token.to_ascii_lowercase())
            .as_deref(),
        Some("i" | "install" | "add" | "ci")
    )
}

fn is_volatile_command_flag(token: &str) -> bool {
    let name = token
        .trim_start_matches('-')
        .split_once('=')
        .map(|(name, _)| name)
        .unwrap_or_else(|| token.trim_start_matches('-'));
    matches!(
        name,
        "commit-hash" | "commit-message" | "commit" | "sha" | "hash"
    )
}

fn is_generic_command(tokens: &[&str]) -> bool {
    if tokens.is_empty() {
        return true;
    }
    let joined = tokens.join(" ").to_ascii_lowercase();
    if matches!(
        joined.as_str(),
        "cargo test"
            | "cargo build"
            | "cargo check"
            | "cargo clippy"
            | "cargo nextest run"
            | "cargo llvm-cov"
            | "npm test"
            | "npm run build"
            | "yarn test"
            | "pnpm test"
            | "npx"
            | "node"
            | "wrangler --version"
            | "wrangler version"
    ) {
        return true;
    }
    let distinctive = tokens.iter().any(|token| {
        token.contains('/')
            || token.contains('\\')
            || (token.starts_with("--") && token.contains('='))
            || token.contains('@')
    });
    tokens.len() < 3 && !distinctive
}

/// Preserve the shipped signature algorithm only for looking up existing
/// compiler and per-job test tags, including metadata-only test identities.
// compat-until: 2026-10-24 (107a760958ac)
pub(super) fn legacy_signature(lines: &[(LineKind, &str)], step: &str) -> String {
    if lines
        .last()
        .is_some_and(|(kind, _)| matches!(kind, LineKind::RunCommand | LineKind::CommandBody))
    {
        return legacy_temp_name_normalize_signature(&step.to_ascii_lowercase());
    }
    let legacy: Vec<_> = lines
        .iter()
        .map(|(kind, line)| {
            let kind = match kind {
                LineKind::CompilerDiagnostic
                | LineKind::CargoStatus
                | LineKind::LabelledDiagnostic => {
                    if signature_payload(line).contains("##[error]") {
                        LineKind::ErrorAnnotated
                    } else if legacy_marker_line(signature_payload(line).trim()) {
                        LineKind::Marker
                    } else {
                        LineKind::Content
                    }
                }
                LineKind::Content if legacy_marker_line(signature_payload(line).trim()) => {
                    LineKind::Marker
                }
                other => *other,
            };
            (kind, *line)
        })
        .collect();
    // Do not use the current last-of-rank selector: these keys were persisted
    // with the first diagnostic, including substring matches in guard names.
    [
        LineKind::ConcreteDiagnostic,
        LineKind::ErrorAnnotated,
        LineKind::Marker,
    ]
    .iter()
    .find_map(|wanted| legacy.iter().position(|(kind, _)| kind == wanted))
    .or_else(|| {
        legacy.iter().enumerate().find_map(|(index, (kind, _))| {
            if *kind != LineKind::GenericTrailer {
                return None;
            }
            let previous = legacy[..index].iter().rposition(|(kind, line)| {
                let payload = signature_payload(line);
                *kind == LineKind::Content
                    && payload.chars().any(char::is_alphanumeric)
                    && !payload.trim().starts_with("##[")
            })?;
            (!legacy[previous + 1..index].iter().any(|(kind, _)| {
                matches!(
                    kind,
                    LineKind::RunCommand | LineKind::CommandBody | LineKind::EndGroup
                )
            }))
            .then_some(previous)
        })
    })
    .map(|index| legacy_temp_name_normalize_signature(&signature_payload(legacy[index].1)))
    .unwrap_or_else(|| legacy_temp_name_normalize_signature(&step.to_ascii_lowercase()))
}

/// Frozen substring matcher for the persisted compiler-owner key. Retain the
/// original successful-test/header and assertion-payload exclusions when a
/// current Content line is restored to its old Marker classification.
// compat-until: 2026-11-22 (e6ecde60b227)
fn legacy_marker_line(lowered: &str) -> bool {
    let trimmed = lowered.trim();
    let successful_test = trimmed
        .strip_prefix("test ")
        .and_then(|rest| rest.rsplit_once(" ... "))
        .is_some_and(|(_, status)| {
            let status = status.trim();
            status == "ok"
                || status.starts_with("ok ")
                || status == "ignored"
                || status.starts_with("ignored ")
        });
    !matches!(trimmed, "failures:" | "errors:" | "successes:")
        && !trimmed.starts_with("test result:")
        && !successful_test
        && !["left:", "right:", "left =", "right ="]
            .iter()
            .any(|prefix| trimmed.starts_with(prefix))
        && ERROR_MARKERS.iter().any(|marker| lowered.contains(marker))
}

/// A conservative proof for cross-job merging. Preserve diagnostic operands
/// and line/column numbers: display normalization deliberately erases numbers
/// and truncates text, so it is not strong enough for a compiler cause key.
pub(super) fn compiler_cause(log: &str) -> Option<String> {
    compiler_identity(log, true)
}

/// Complete diagnostic set for open-owner coverage. Keep codes, operands and
/// file paths, but ignore source coordinates that move during unrelated edits.
pub(super) fn compiler_diagnostic_set(log: &str) -> Option<String> {
    compiler_identity(log, false)
}

fn compiler_identity(log: &str, include_coordinates: bool) -> Option<String> {
    let lines = classify_log_lines(log);
    let mut causes = BTreeSet::new();
    for (index, (kind, line)) in lines.iter().enumerate() {
        let payload = strip_ansi_sequences(log_payload(line));
        let payload = payload.trim();
        let diagnostic = if *kind == LineKind::CompilerDiagnostic {
            payload.strip_prefix("##[error]").unwrap_or(payload).trim()
        } else if matches!(kind, LineKind::Marker | LineKind::Content) {
            let Some(diagnostic) = wrapped_compiler_error(payload) else {
                continue;
            };
            diagnostic
        } else {
            continue;
        };
        let location = lines
            .get(index + 1)
            .map(|(_, line)| strip_ansi_sequences(log_payload(line)))?;
        let location = location.trim().strip_prefix("-->")?.trim();
        let (path_line, column) = location.rsplit_once(':')?;
        let (path, line_number) = path_line.rsplit_once(':')?;
        if path.starts_with('/')
            || path.contains("..")
            || !path.ends_with(".rs")
            || line_number.parse::<u64>().is_err()
            || column.parse::<u64>().is_err()
        {
            return None;
        }
        let source = if include_coordinates { location } else { path };
        causes.insert(format!("{diagnostic} @ {source}"));
    }
    (!causes.is_empty()).then(|| causes.into_iter().collect::<Vec<_>>().join("; "))
}

/// Build wrappers can prefix the compiler's first error line with their
/// command failure. Require the exit-status form and a Rust error code.
fn wrapped_compiler_error(payload: &str) -> Option<&str> {
    let (prefix, diagnostic) = payload.split_once("): ")?;
    let (_, exit_code) = prefix.rsplit_once(" failed (exit ")?;
    exit_code.parse::<u32>().ok()?;
    let (code, message) = diagnostic.strip_prefix("error[E")?.split_once("]:")?;
    (code.len() == 4
        && code.bytes().all(|byte| byte.is_ascii_digit())
        && !message.trim().is_empty())
    .then_some(diagnostic)
}

/// Lines the description excerpt drops: parameter dumps, group ends, runner
/// bookkeeping and cargo progress.
fn skip_from_excerpt(kind: LineKind) -> bool {
    matches!(
        kind,
        LineKind::CommandBody
            | LineKind::ParamDump
            | LineKind::EndGroup
            | LineKind::Bookkeeping
            | LineKind::CargoStatus
    )
}

/// Command line plus the failure region, never a head-biased env dump.
///
/// The `##[group]Run …` line is useful reproduction context. The selected diagnostic and its following
/// source location take precedence over oversized wrapper arguments. The
/// `env:` / `with:` dump that follows the command is never the evidence.
/// The remaining block is a bounded window around the diagnostic, capped at
/// `max_bytes` on that region rather than the log head.
pub(super) fn render_failed_step_excerpt(log: &str, max_bytes: usize) -> FailedStepExcerpt {
    let lines = classify_log_lines(log);
    let anchor = diagnostic_anchor(&lines).or_else(|| {
        lines
            .iter()
            .position(|(kind, _)| *kind == LineKind::GenericTrailer)
    });

    let command = lines[..anchor.map_or(lines.len(), |index| index + 1)]
        .iter()
        .rposition(|(kind, _)| *kind == LineKind::RunCommand);

    let Some(anchor_idx) = anchor else {
        return FailedStepExcerpt {
            body: command
                .map(|index| lines[index].1)
                .unwrap_or("")
                .to_string(),
            has_anchor: false,
            complete: false,
        };
    };

    const LINES_BEFORE: usize = 24;
    const LINES_AFTER: usize = 12;
    let kept: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, (kind, _))| !skip_from_excerpt(*kind))
        .map(|(idx, _)| idx)
        .collect();
    let anchor_in_kept = kept.iter().position(|idx| *idx == anchor_idx).unwrap_or(0);
    let start = anchor_in_kept.saturating_sub(LINES_BEFORE);
    let end = (anchor_in_kept + 1 + LINES_AFTER).min(kept.len());
    let mut window = kept[start..end].to_vec();
    if let Some(command) = command
        && !window.contains(&command)
    {
        window.insert(0, command);
    }
    let anchor_start = window
        .iter()
        .take_while(|index| **index != anchor_idx)
        .map(|index| lines[*index].1.len() + 1)
        .sum();
    let joined = window
        .iter()
        .map(|index| lines[*index].1)
        .collect::<Vec<_>>()
        .join("\n");
    FailedStepExcerpt {
        body: cap_bytes_around_line(&joined, anchor_start, lines[anchor_idx].1.len(), max_bytes),
        has_anchor: true,
        complete: joined.len() <= max_bytes,
    }
}

fn cap_bytes_around_line(
    text: &str,
    anchor_start: usize,
    anchor_len: usize,
    max_bytes: usize,
) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    if anchor_len >= max_bytes {
        return truncate_bytes(&text[anchor_start..anchor_start + anchor_len], max_bytes);
    }
    let extra = max_bytes - anchor_len;
    let want_before = extra / 3;
    let mut start = anchor_start.saturating_sub(want_before);
    while start < anchor_start && !text.is_char_boundary(start) {
        start += 1;
    }
    if start > 0
        && let Some(newline) = text[start..anchor_start].find('\n')
    {
        start += newline + 1;
    }
    let mut end = start.saturating_add(max_bytes).min(text.len());
    if end < anchor_start + anchor_len {
        end = (anchor_start + anchor_len).min(text.len());
        start = end.saturating_sub(max_bytes);
        while start > 0 && !text.is_char_boundary(start) {
            start -= 1;
        }
    }
    while end > anchor_start + anchor_len && !text.is_char_boundary(end) {
        end -= 1;
    }
    if end < text.len()
        && let Some(newline) = text[anchor_start + anchor_len..end].rfind('\n')
    {
        end = anchor_start + anchor_len + newline;
    }
    let mut out = String::new();
    if start > 0 {
        out.push_str("[...]\n");
    }
    out.push_str(&text[start..end]);
    if end < text.len() {
        out.push_str(&format!(
            "\n[... truncated at {max_bytes} B for the task description; the full excerpt is in \
             the sweep run's step output ...]"
        ));
    }
    out
}

/// `query_errors` entries for this cluster's failed-step log fetch, if any.
pub(super) fn relevant_log_query_errors<'a>(
    evidence: &'a CiEvidenceSnapshot,
    runs: &[CapturedFailure],
) -> Vec<&'a CiEvidenceError> {
    let run_ids: BTreeSet<String> = runs
        .iter()
        .map(|run| run.row.run.run_id.display())
        .filter(|id| !id.is_empty())
        .collect();
    evidence
        .query_errors
        .iter()
        .flatten()
        .filter(|error| {
            let query = scalar_text(error.query.as_ref());
            let run_id = scalar_text(error.run_id.as_ref());
            matches!(query.as_str(), "run_logs" | "run_logs_all") && run_ids.contains(&run_id)
        })
        .collect()
}

/// Where the excerpt names a source file in a compiler or test-panic location
/// (`--> path:line:col`, `panicked at path:line:col`), extract a `file:` context
/// selector for it so CI-sweep tasks are filed with scope.
pub(super) fn extract_context_files_from_log(log: &str) -> Vec<String> {
    let mut files = BTreeSet::new();
    for (kind, line) in classify_log_lines(log) {
        if matches!(
            kind,
            LineKind::RunCommand | LineKind::CommandBody | LineKind::ParamDump | LineKind::EndGroup
        ) {
            continue;
        }
        if let Some(arrow_idx) = line.find("-->") {
            let after = &line[arrow_idx + 3..];
            for token in after.split_whitespace() {
                if let Some(path) = extract_path_from_location_token(token) {
                    files.insert(format!("file:{path}"));
                    break;
                }
            }
        }
        if let Some(panic_idx) = line.find("panicked at") {
            let after = &line[panic_idx + "panicked at".len()..];
            for token in after.split_whitespace() {
                if let Some(path) = extract_path_from_location_token(token) {
                    files.insert(format!("file:{path}"));
                    break;
                }
            }
        }
    }
    files.into_iter().collect()
}

fn extract_path_from_location_token(token: &str) -> Option<String> {
    let cleaned = strip_ansi_sequences(token);
    let trimmed = cleaned.trim_matches(|c: char| {
        c == '\''
            || c == '"'
            || c == '`'
            || c == ':'
            || c == ','
            || c == '('
            || c == ')'
            || c == '['
            || c == ']'
    });
    let (rest, col_or_line) = trimmed.rsplit_once(':')?;
    if col_or_line.is_empty() || !col_or_line.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let path = if let Some((path_part, line)) = rest.rsplit_once(':') {
        if !line.is_empty() && line.chars().all(|c| c.is_ascii_digit()) {
            path_part
        } else {
            rest
        }
    } else {
        rest
    };
    let normalized = path.replace('\\', "/");
    let path = normalized.strip_prefix("./").unwrap_or(&normalized);
    if path.is_empty()
        || path.starts_with('/')
        || path.starts_with('\\')
        || path.contains("..")
        || path.contains("://")
        || path.starts_with('~')
        || (path.len() >= 2
            && path.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && path.chars().nth(1) == Some(':'))
        || path.starts_with(".cargo/")
        || path.contains("/.cargo/")
        || path.starts_with("target/")
        || path.contains("/target/")
        || path.starts_with("library/std/")
        || path.starts_with("library/core/")
        || path.starts_with("library/alloc/")
        || !is_likely_source_path(path)
    {
        return None;
    }
    Some(path.to_string())
}

fn is_likely_source_path(path: &str) -> bool {
    const SOURCE_EXTENSIONS: &[&str] = &[
        ".rs", ".toml", ".sh", ".c", ".cpp", ".cc", ".h", ".hpp", ".js", ".ts", ".py", ".yaml",
        ".yml", ".json",
    ];
    SOURCE_EXTENSIONS.iter().any(|ext| path.ends_with(ext))
}

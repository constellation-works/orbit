//! Failed-step log classification and the normalized error signature: the
//! root-cause identity CI collection compares to decide whether a red run
//! reproduced, and CI failure filing keys its dedupe on.
//!
//! One owner, so a reproduction is judged by exactly the identity a filed
//! task carries.

use orbit_tools::github_cli::strip_ansi_sequences;

/// Lines a runner emits when something breaks.
pub const ERROR_MARKERS: &[&str] = &[
    "error",
    "failed",
    "failure",
    "panicked",
    "assertion",
    "exit code",
    "not ok",
    "fatal",
];

/// The step column `gh run view --log*` prints when it cannot attribute a log
/// line to a step. Some runs label every line of a job this way.
pub const UNATTRIBUTED_STEP: &str = "UNKNOWN STEP";

/// Longest normalized signature kept; longer ones end in `…`.
const MAX_SIGNATURE_CHARS: usize = 200;

/// A failed step's normalized root-cause line.
pub struct ErrorSignature {
    pub text: String,
    /// True when no diagnostic line survived and `text` is the step name.
    pub step_fallback: bool,
}

/// What one runner log line is, for signature and excerpt selection.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LineKind {
    RunCommand,
    /// Printed source inside the runner command group, never emitted evidence.
    CommandBody,
    ParamDump,
    EndGroup,
    CompilerDiagnostic,
    CargoStatus,
    ConcreteDiagnostic,
    ErrorAnnotated,
    /// A line-initial named diagnostic, for example cargo-deny's vulnerability.
    LabelledDiagnostic,
    GenericTrailer,
    Marker,
    Bookkeeping,
    Content,
}

/// How every line of an excerpt names the job's one failed step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepBinding {
    /// Every line's step column is the failed step.
    Named,
    /// Every line's step column is [`UNATTRIBUTED_STEP`].
    Unattributed,
}

/// File names cited as `path:line[:column]` in emitted failed-step output.
///
/// This deliberately has no extension list: lockfiles and generated files
/// can carry diagnostics too. Callers must validate these untrusted tokens
/// as repository paths and check that they name blobs at the observed head.
pub(crate) fn cited_location_paths(log: &str) -> std::collections::BTreeSet<String> {
    let mut paths = std::collections::BTreeSet::new();
    for (kind, line) in classify_log_lines(log) {
        if matches!(
            kind,
            LineKind::RunCommand | LineKind::CommandBody | LineKind::ParamDump | LineKind::EndGroup
        ) {
            continue;
        }
        let payload = strip_ansi_sequences(log_payload(line));
        for token in payload.split_whitespace() {
            let token = token.trim_start_matches(['\'', '"', '`', '(', '[']);
            let Some((path, location)) = token.split_once(':') else {
                continue;
            };
            let line_number = location
                .split(':')
                .next()
                .unwrap_or_default()
                .trim_end_matches([',', ')', ']', '\'', '"', '`']);
            if !path.is_empty()
                && !line_number.is_empty()
                && line_number.bytes().all(|byte| byte.is_ascii_digit())
            {
                paths.insert(path.strip_prefix("./").unwrap_or(path).to_string());
            }
        }
    }
    paths
}

/// Reduce a failed-step log to one normalized line that survives a rerun.
///
/// Reruns of the same regression differ in timestamps, durations, run numbers,
/// ANSI styling, and paths under a run-specific temp directory. Normalizing
/// those away is what lets an hourly sweep recognize the same root cause
/// instead of filing it again every hour.
///
/// Preference order, so a generic wrapper cannot fragment one evidenced
/// failure or collapse distinct ones:
/// 1. A coded compiler diagnostic (`error[E0062]: …`).
/// 2. A concrete test/panic identity: first the harness verdict naming the
///    failing test (`test … FAILED`, nextest `FAIL […]`, a name listed after
///    libtest `failures:`), then that test's captured `thread '…' panicked`
///    output, which is detail of the same failure rather than its identity.
/// 3. A specific `##[error]` annotation.
/// 4. A labelled diagnostic (`error[vulnerability]: …`).
/// 5. Any remaining marker diagnostic (compiler `error:`, `assertion failed`).
/// 6. The nearest unannotated content line with letters or digits before a generic trailer,
///    excluding `ci-await-api:` bookkeeping the waiter prints after its own report.
/// 7. The failing step name, labelled as a fallback — used when the excerpt
///    only has wrappers, bookkeeping, or assertion payload.
///
/// Within one rank (and within the two concrete tiers) diagnostics prefer
/// the last one before the process-exit trailer.
///
/// Generic trailers include GitHub's process-completed / `The process '…'
/// failed with exit code` / action-failed annotations, cargo's
/// `test failed, to rerun pass` wrappers, and nextest cancellation/summary
/// lines. Assertion `left:`/`right:` dumps are not signatures even when they
/// contain marker words. Raw excerpt bytes stay in the filed description;
/// ANSI is stripped only for classification and the normalized signature.
pub fn error_signature(log_excerpt: &str, step: &str) -> ErrorSignature {
    signature_with(log_excerpt, step, normalize_signature)
}

/// [`error_signature`] as recorded before temp-directory names were collapsed.
/// Only for matching signatures and keys already stored on tasks.
// compat-until: 2027-01-27 (ORB-42643)
pub fn legacy_temp_name_error_signature(log_excerpt: &str, step: &str) -> ErrorSignature {
    signature_with(log_excerpt, step, legacy_temp_name_normalize_signature)
}

fn signature_with(log_excerpt: &str, step: &str, normalize: fn(&str) -> String) -> ErrorSignature {
    let lines = classify_log_lines(log_excerpt);
    if let Some(index) = diagnostic_anchor(&lines) {
        return ErrorSignature {
            text: normalize(&signature_payload(lines[index].1)),
            step_fallback: false,
        };
    }
    ErrorSignature {
        text: normalize(&step.to_ascii_lowercase()),
        step_fallback: true,
    }
}

/// Signature and display must agree on the strongest diagnostic, independent
/// of where setup output or a process-exit wrapper appears in the command.
pub fn diagnostic_anchor(lines: &[(LineKind, &str)]) -> Option<usize> {
    if lines
        .last()
        .is_some_and(|(kind, _)| matches!(kind, LineKind::RunCommand | LineKind::CommandBody))
    {
        return None;
    }
    // Cleanup output after the failing process exited is not its cause.
    let end = lines
        .iter()
        .rposition(|(kind, line)| {
            *kind == LineKind::GenericTrailer && {
                let payload = signature_payload(line);
                is_generic_runner_completion(&payload) || is_generic_process_failed(&payload)
            }
        })
        .map_or(lines.len(), |index| index + 1);
    let lines = &lines[..end];
    if let Some(index) = lines
        .iter()
        .rposition(|(kind, _)| *kind == LineKind::CompilerDiagnostic)
    {
        return Some(index);
    }
    // A harness verdict names the failing test; a `thread '…' panicked` line
    // below it is that same test's captured output. Preferring the verdict
    // keeps one stable identity when both are emitted (for example nextest's
    // `FAIL […]` line followed by the test's panic detail).
    if let Some(index) = lines
        .iter()
        .rposition(|(kind, line)| *kind == LineKind::ConcreteDiagnostic && !is_captured_panic(line))
    {
        return Some(index);
    }
    if let Some(index) = lines
        .iter()
        .rposition(|(kind, _)| *kind == LineKind::ConcreteDiagnostic)
    {
        return Some(index);
    }
    for wanted in [
        LineKind::ErrorAnnotated,
        LineKind::LabelledDiagnostic,
        LineKind::Marker,
    ] {
        if let Some(index) = lines
            .iter()
            .rposition(|(kind, line)| *kind == wanted && !is_await_success(line))
        {
            return Some(index);
        }
    }
    for (index, (kind, _)) in lines.iter().enumerate().rev() {
        if *kind == LineKind::GenericTrailer
            && let Some(previous) = lines[..index]
                .iter()
                .rposition(|(kind, line)| *kind == LineKind::Content && is_diagnostic_content(line))
            && !lines[previous + 1..index].iter().any(|(kind, _)| {
                matches!(
                    kind,
                    LineKind::RunCommand | LineKind::CommandBody | LineKind::EndGroup
                )
            })
        {
            return Some(previous);
        }
    }
    // Preserve a waiter failure even without a trailer anchor.
    lines
        .iter()
        .rposition(|(kind, line)| *kind == LineKind::Content && is_await_waiter_signal(line))
}

/// Waiter diagnostics exclude its success reports and API bookkeeping.
fn is_await_waiter_signal(line: &str) -> bool {
    signature_payload(line).trim().starts_with("ci-await:") && !is_await_success(line)
}

fn is_await_success(line: &str) -> bool {
    let payload = signature_payload(line);
    let Some(rest) = payload.trim().strip_prefix("ci-await:") else {
        return false;
    };
    rest.contains(" succeeded started=") || rest.contains(" awaited jobs succeeded")
}

/// `ci-await-api:` counters the waiter prints in a `finally` block, after any
/// timeout it just reported. Bookkeeping, not a diagnostic.
fn is_await_api_bookkeeping(line: &str) -> bool {
    signature_payload(line).trim().starts_with("ci-await-api:")
}

/// Bounded raw evidence around the same emitted diagnostic used for identity.
/// With no diagnostic, retain bounded context without asserting a cause.
pub fn diagnostic_excerpt(log: &str, max_bytes: usize) -> String {
    let lines = classify_log_lines(log);
    let anchor = diagnostic_anchor(&lines);
    let offset = anchor
        .map(|index| {
            log.split_inclusive('\n')
                .take(index)
                .map(str::len)
                .sum::<usize>()
        })
        .unwrap_or(0);
    let anchor_len = anchor.map(|index| lines[index].1.len()).unwrap_or(0);
    let mut start = offset.saturating_sub(max_bytes.saturating_sub(anchor_len) / 3);
    while !log.is_char_boundary(start) {
        start += 1;
    }
    let mut end = start.saturating_add(max_bytes).min(log.len());
    while !log.is_char_boundary(end) {
        end -= 1;
    }
    log[start..end].to_string()
}

fn is_compiler_diagnostic(payload: &str) -> bool {
    let payload = payload.strip_prefix("##[error]").unwrap_or(payload).trim();
    let Some(rest) = payload.strip_prefix("error[e") else {
        return false;
    };
    let Some((code, message)) = rest.split_once("]:") else {
        return false;
    };
    code.len() == 4 && code.bytes().all(|byte| byte.is_ascii_digit()) && !message.trim().is_empty()
}

fn is_labelled_diagnostic(payload: &str) -> bool {
    let Some((label, message)) = payload
        .strip_prefix("error[")
        .and_then(|rest| rest.split_once("]:"))
    else {
        return false;
    };
    label.bytes().any(|byte| byte.is_ascii_alphabetic())
        && label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b':'))
        && !message.trim().is_empty()
}

fn is_cargo_status(payload: &str) -> bool {
    [
        "compiling ",
        "checking ",
        "downloading ",
        "downloaded ",
        "fresh ",
        "error: could not compile ",
        "warning: build failed",
        "for more information about this error",
    ]
    .iter()
    .any(|prefix| payload.starts_with(prefix))
}

/// Concrete failing test names exposed in `log` (nextest `FAIL [...]` verdicts,
/// libtest `test <name> ... FAILED` verdicts, and libtest `failures:` entries),
/// deduplicated in emission order.
pub(crate) fn failing_test_names(log: &str) -> Vec<String> {
    let mut names = Vec::new();
    for (kind, line) in classify_log_lines(log) {
        if kind != LineKind::ConcreteDiagnostic || is_captured_panic(line) {
            continue;
        }
        let payload = strip_ansi_sequences(log_payload(line));
        let trimmed = payload.trim();
        let lowered = trimmed.to_ascii_lowercase();
        let extracted = if is_nextest_fail_line(&lowered) {
            trimmed
                .split_once(']')
                .map(|(_, rest)| rest.trim())
                .map(|rest| {
                    if rest.starts_with('(')
                        && let Some((_, after)) = rest.split_once(')')
                    {
                        after.trim()
                    } else {
                        rest
                    }
                })
        } else if is_failed_test_result(&lowered) {
            let prefix_len = "test ".len();
            trimmed
                .get(prefix_len..)
                .and_then(|rest| rest.rsplit_once(" ... "))
                .map(|(name, _)| name.trim())
        } else {
            (!trimmed.contains(' ')).then_some(trimmed)
        };
        if let Some(name) = extracted.filter(|name| !name.is_empty())
            && !names.iter().any(|existing| existing == name)
        {
            names.push(name.to_string());
        }
    }
    names
}

/// Classify each line of a failed-step log. A runner's command display lasts
/// from `Run` through its unindented closing group; its body is source context,
/// including lines that resemble compiler, test, or annotation output.
pub fn classify_log_lines(log: &str) -> Vec<(LineKind, &str)> {
    let mut in_param_block = false;
    // An orphan closing group can be the tail of a printed command whose
    // opener was omitted. Keep that prefix as context, never as a cause.
    let mut in_command = log
        .lines()
        .find_map(|line| {
            let payload = signature_payload(line);
            if payload.starts_with("##[group]") {
                Some(false)
            } else if payload.trim_end() == "##[endgroup]" {
                Some(true)
            } else {
                None
            }
        })
        .unwrap_or(false);
    let mut after_failures_header = false;
    let mut out = Vec::new();
    for line in log.lines() {
        let payload = signature_payload(line);
        let lowered = payload.trim();
        let indented = payload.starts_with(' ') || payload.starts_with('\t');
        let kind = if in_command && payload.trim_end() != "##[endgroup]" {
            LineKind::CommandBody
        } else if payload.trim_end() == "##[endgroup]" {
            in_command = false;
            in_param_block = false;
            LineKind::EndGroup
        } else if is_run_command_payload(lowered) {
            in_command = true;
            in_param_block = false;
            after_failures_header = false;
            LineKind::RunCommand
        } else if lowered.contains("##[endgroup]") {
            in_param_block = false;
            LineKind::EndGroup
        } else if lowered == "env:" || lowered == "with:" {
            in_param_block = true;
            LineKind::ParamDump
        } else if in_param_block && (indented || lowered.is_empty()) {
            LineKind::ParamDump
        } else {
            in_param_block = false;
            if is_generic_trailer(lowered) {
                LineKind::GenericTrailer
            } else if is_compiler_diagnostic(lowered) {
                LineKind::CompilerDiagnostic
            } else if is_cargo_status(lowered) {
                LineKind::CargoStatus
            } else if lowered.contains("##[error]") {
                LineKind::ErrorAnnotated
            } else if is_runner_bookkeeping(lowered)
                || is_successful_ci_test_route_summary(lowered)
                || is_successful_node_test_verdict(lowered)
                || lowered.contains("##[group]")
            {
                LineKind::Bookkeeping
            } else if is_concrete_diagnostic(&payload, lowered, after_failures_header) {
                LineKind::ConcreteDiagnostic
            } else if is_labelled_diagnostic(lowered) {
                LineKind::LabelledDiagnostic
            } else if is_error_marker_line(lowered) && !is_assertion_payload(lowered) {
                LineKind::Marker
            } else {
                LineKind::Content
            }
        };
        if matches!(kind, LineKind::RunCommand | LineKind::CommandBody) {
            after_failures_header = false;
        } else if lowered == "failures:" || lowered == "errors:" {
            after_failures_header = true;
        } else if is_libtest_stdout_header(lowered) || lowered.starts_with("test result:") {
            after_failures_header = false;
        }
        out.push((kind, line));
    }
    out
}

/// A runner, cargo or nextest wrapper line that names no specific cause.
pub fn is_generic_trailer(lowered: &str) -> bool {
    is_generic_runner_completion(lowered)
        || is_generic_process_failed(lowered)
        || is_generic_action_failed(lowered)
        || is_cargo_test_wrapper(lowered)
        || is_nextest_cancellation(lowered)
        || is_nextest_summary(lowered)
        || lowered.contains("tests were not run due to test failure")
}

fn is_generic_runner_completion(lowered: &str) -> bool {
    let Some(message) = lowered.trim().strip_prefix("##[error]") else {
        return false;
    };
    let Some(exit_code) = message
        .trim()
        .strip_prefix("process completed with exit code ")
    else {
        return false;
    };
    let exit_code = exit_code.trim_end_matches('.');
    !exit_code.is_empty() && exit_code.chars().all(|ch| ch.is_ascii_digit())
}

fn is_generic_process_failed(lowered: &str) -> bool {
    let Some(message) = lowered.trim().strip_prefix("##[error]") else {
        return false;
    };
    let message = message.trim().trim_end_matches('.');
    let Some(rest) = message.strip_prefix("the process ") else {
        return false;
    };
    rest.contains(" failed with exit code ")
}

fn is_generic_action_failed(lowered: &str) -> bool {
    let Some(message) = lowered.trim().strip_prefix("##[error]") else {
        return false;
    };
    let message = message
        .trim()
        .trim_start_matches(|ch: char| !ch.is_ascii_alphabetic());
    message == "action failed"
}

fn is_cargo_test_wrapper(lowered: &str) -> bool {
    let message = lowered
        .trim()
        .strip_prefix("error:")
        .map(str::trim)
        .unwrap_or_else(|| lowered.trim());
    message.starts_with("test failed, to rerun pass")
        || message == "test run failed"
        || message.starts_with("process didn't exit successfully:")
}

fn is_nextest_cancellation(lowered: &str) -> bool {
    lowered
        .trim()
        .trim_end_matches(':')
        .trim()
        .starts_with("cancelling due to test failure")
}

fn is_nextest_summary(lowered: &str) -> bool {
    let trimmed = lowered.trim();
    trimmed.starts_with("summary [") && trimmed.contains("tests run:")
}

fn is_concrete_diagnostic(payload: &str, lowered: &str, after_failures_header: bool) -> bool {
    is_panic_line(lowered)
        || is_failed_test_result(lowered)
        || is_nextest_fail_line(lowered)
        || is_libtest_listed_failure_name(payload, after_failures_header)
}

fn is_panic_line(lowered: &str) -> bool {
    lowered.contains("panicked at")
        && (lowered.contains("thread '") || lowered.contains("thread \""))
}

/// Captured `thread '…' panicked` output from the failing test itself, as
/// opposed to the harness verdict lines that name that test. Partitioning
/// concrete diagnostics this way is exact: a verdict line never contains a
/// panic attribution, and a panic line always contains spaces, so it never
/// matches the verdict shapes (`FAIL [`, `test … ... FAILED`, or a bare
/// listed failure name).
fn is_captured_panic(line: &str) -> bool {
    is_panic_line(&signature_payload(line))
}

fn is_failed_test_result(lowered: &str) -> bool {
    let Some(rest) = lowered.strip_prefix("test ") else {
        return false;
    };
    let Some((_, status)) = rest.rsplit_once(" ... ") else {
        return false;
    };
    let status = status.trim();
    status == "failed" || status.starts_with("failed ")
}

fn is_nextest_fail_line(lowered: &str) -> bool {
    let Some(rest) = lowered.trim().strip_prefix("fail") else {
        return false;
    };
    rest.trim_start().starts_with('[')
}

pub fn is_libtest_stdout_header(lowered: &str) -> bool {
    let trimmed = lowered.trim();
    trimmed.starts_with("---- ")
        && (trimmed.ends_with(" stdout ----") || trimmed.ends_with(" stderr ----"))
}

fn is_libtest_listed_failure_name(payload: &str, after_failures_header: bool) -> bool {
    if !after_failures_header {
        return false;
    }
    let indented = payload.starts_with(' ') || payload.starts_with('\t');
    if !indented {
        return false;
    }
    let trimmed = payload.trim();
    !trimmed.is_empty()
        && !trimmed.contains(' ')
        && !trimmed.starts_with("----")
        && !trimmed.starts_with("thread")
        && !trimmed.starts_with("error")
        && !trimmed.starts_with("note:")
        && !trimmed.starts_with("assertion")
}

fn is_assertion_payload(lowered: &str) -> bool {
    let trimmed = lowered.trim_start();
    trimmed.starts_with("left:")
        || trimmed.starts_with("right:")
        || trimmed.starts_with("left =")
        || trimmed.starts_with("right =")
}

fn is_diagnostic_content(line: &str) -> bool {
    let payload = signature_payload(line);
    let trimmed = payload.trim();
    trimmed.chars().any(char::is_alphanumeric)
        && !trimmed.starts_with("##[")
        && !is_await_api_bookkeeping(line)
        && !is_await_success(line)
}

/// The `##[group]Run …` line that opens a step's command.
pub fn is_run_command_payload(payload: &str) -> bool {
    let lowered = payload.trim().to_ascii_lowercase();
    lowered.starts_with("##[group]run ") || lowered == "##[group]run"
}

fn is_runner_bookkeeping(lowered: &str) -> bool {
    lowered.starts_with("head is now at") || lowered.starts_with("syncing repository")
}

/// Node's `node --test` reporter prefixes a passing assertion with a checkmark
/// (`✔`/`✓`), keeping the test name verbatim. A name can contain any error
/// marker word, but the verdict shape is status output rather than a
/// diagnostic. Failing assertions use a different mark (`✖`), so they keep
/// their diagnostic rank. Bookkeeping (rather than content) keeps a later
/// passing verdict from becoming the nearest-content fallback ahead of an
/// earlier diagnostic.
fn is_successful_node_test_verdict(lowered: &str) -> bool {
    let trimmed = lowered.trim();
    trimmed.starts_with('✔') || trimmed.starts_with('✓')
}

/// `check-ci-macos` prints this successful routing summary after a filtered
/// test selector matches. A test name can contain any error marker word, but
/// the exact summary shape is status output rather than a diagnostic.
fn is_successful_ci_test_route_summary(lowered: &str) -> bool {
    let Some(summary) = lowered.strip_prefix("check-ci-macos: ") else {
        return false;
    };
    let Some((_, matched)) = summary.rsplit_once(" matched ") else {
        return false;
    };
    let Some(count) = matched.strip_suffix(" tests") else {
        return false;
    };
    !count.is_empty() && count.bytes().all(|byte| byte.is_ascii_digit())
}

/// Unanchored marker hit that is an actual diagnostic, not a passing test or
/// cargo/libtest section header. Those headers are identical across distinct
/// panics, and success lines often contain `error`/`failure` in the test name.
pub fn is_error_marker_line(lowered: &str) -> bool {
    if is_libtest_non_diagnostic(lowered) {
        return false;
    }
    ERROR_MARKERS.iter().any(|marker| {
        lowered.match_indices(marker).any(|(start, _)| {
            !lowered[..start]
                .chars()
                .next_back()
                .is_some_and(is_identifier_or_path_char)
                && !lowered[start + marker.len()..]
                    .chars()
                    .next()
                    .is_some_and(is_identifier_or_path_char)
        })
    })
}

fn is_identifier_or_path_char(ch: char) -> bool {
    ch.is_alphanumeric() || matches!(ch, '_' | '-' | '.' | '/' | '\\')
}

fn is_libtest_non_diagnostic(lowered: &str) -> bool {
    let trimmed = lowered.trim();
    matches!(trimmed, "failures:" | "errors:" | "successes:")
        || trimmed.starts_with("test result:")
        || is_successful_test_result(trimmed)
        || is_tap_non_diagnostic(trimmed)
}

/// TAP captions and successful result lines are status output even when their
/// test names contain words such as `failed` or `error`.
fn is_tap_non_diagnostic(lowered: &str) -> bool {
    if lowered.starts_with("# subtest:") {
        return true;
    }

    let Some(rest) = lowered.strip_prefix("ok ") else {
        return false;
    };
    let Some((number, result)) = rest.split_once(' ') else {
        return false;
    };
    if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }

    if result.starts_with("- ") {
        return true;
    }
    let Some(directive) = result.strip_prefix("# ") else {
        return false;
    };
    matches!(directive.split_whitespace().next(), Some("skip" | "todo"))
}

/// `test <name> ... ok` / `ignored`, with an optional timing suffix.
fn is_successful_test_result(lowered: &str) -> bool {
    let Some(rest) = lowered.strip_prefix("test ") else {
        return false;
    };
    let Some((_, status)) = rest.rsplit_once(" ... ") else {
        return false;
    };
    let status = status.trim();
    status == "ok"
        || status.starts_with("ok ")
        || status == "ignored"
        || status.starts_with("ignored ")
}

/// The first `workflow.ci_infrastructure_signatures` entry a line the job
/// emitted starts with. The script text of a run step is not emitted output,
/// and a prefix keeps a test that quotes the line from matching.
pub fn declared_infrastructure_signature<'a>(
    log: &str,
    signatures: &'a [String],
) -> Option<&'a str> {
    if signatures.is_empty() {
        return None;
    }
    classify_log_lines(log)
        .into_iter()
        .filter(|(kind, _)| {
            !matches!(
                kind,
                LineKind::RunCommand
                    | LineKind::CommandBody
                    | LineKind::ParamDump
                    | LineKind::EndGroup
            )
        })
        .find_map(|(_, line)| {
            let payload = log_payload(line).trim_start();
            signatures
                .iter()
                .find(|signature| payload.starts_with(signature.as_str()))
                .map(String::as_str)
        })
}

/// Job, step and remainder of one `gh run view --log` line (`job`, `step`, rest).
///
/// `None` for a timestamp-led raw job-API line, whose payload may contain tabs,
/// and for a line that does not carry two tab separators.
pub fn log_columns(line: &str) -> Option<(&str, &str, &str)> {
    // Raw job API logs have no job/step columns. Their payload can contain
    // arbitrary tabs, so recognize the leading timestamp before splitting.
    if timestamp_payload(line).is_some() {
        return None;
    }
    let mut columns = line.splitn(3, '\t');
    Some((columns.next()?, columns.next()?, columns.next()?))
}

/// An excerpt belongs to `job` only when every line's job and step columns name
/// that job and one failed step: `step` or [`UNATTRIBUTED_STEP`], the same
/// label on every line. An empty excerpt binds nothing.
pub fn step_binding(text: &str, job: &str, step: &str) -> Option<StepBinding> {
    let mut binding = None;
    for line in text.lines() {
        let (line_job, line_step, _) = log_columns(line)?;
        if line_job != job || (line_step != step && line_step != UNATTRIBUTED_STEP) {
            return None;
        }
        let line_binding = if line_step == UNATTRIBUTED_STEP {
            StepBinding::Unattributed
        } else {
            StepBinding::Named
        };
        if let Some(seen) = binding
            && seen != line_binding
        {
            return None;
        }
        binding = Some(line_binding);
    }
    binding
}

/// Strip a raw timestamp or the `job<TAB>step<TAB>timestamp ` runner columns,
/// preserving payload tabs and indentation used to distinguish printed source.
pub fn log_payload(line: &str) -> &str {
    let rest = match log_columns(line) {
        Some((_job, _step, rest)) => rest,
        // A timestamp-led raw line, or a line without runner columns, still
        // drops a leading timestamp below. Payload tabs stay intact.
        None => line,
    };
    timestamp_payload(rest).unwrap_or(rest)
}

fn timestamp_payload(line: &str) -> Option<&str> {
    line.split_once(' ')
        .filter(|(prefix, _)| {
            prefix.ends_with('Z') && prefix.contains('T') && !prefix.contains('\t')
        })
        .map(|(_, payload)| payload)
}

/// Payload used for classification and the normalized signature: runner
/// columns removed, ANSI styling stripped, lowercased. The filed excerpt keeps
/// the raw line so evidence is not discarded.
pub fn signature_payload(line: &str) -> String {
    strip_ansi_sequences(log_payload(line)).to_ascii_lowercase()
}

/// Collapse the parts of a log line that vary between identical failures:
/// random temp-directory names, bare numbers, long hex blobs, and measurements
/// whose unit is the only stable part (nextest's `FAIL [ 1.399s]` is a
/// different duration on every rerun of the same failing test).
pub fn normalize_signature(lowered: &str) -> String {
    legacy_temp_name_normalize_signature(&collapse_temp_names(lowered))
}

/// Replace the random part of a `.tmpXXXXXX` (Rust `tempfile`) or
/// `tmp.XXXXXX` (`mktemp`) path component, keeping the rest of the path.
///
/// The random part can be all letters, so shape alone decides: the whole
/// component, next to a path separator, with the length those tools generate.
fn collapse_temp_names(lowered: &str) -> String {
    const FORMS: [(&str, &[usize]); 2] = [(".tmp", &[6]), ("tmp.", &[6, 8, 10])];
    let is_separator = |ch: char| matches!(ch, '/' | '\\');
    let mut out = String::with_capacity(lowered.len());
    let mut rest = lowered;
    while !rest.is_empty() {
        let previous = out.chars().next_back();
        let starts_component =
            !previous.is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'));
        let found = FORMS.iter().find_map(|(prefix, lengths)| {
            let name = rest.strip_prefix(prefix).filter(|_| starts_component)?;
            let end = name
                .find(|ch: char| !ch.is_ascii_alphanumeric())
                .unwrap_or(name.len());
            let after = &name[end..];
            let mut following = after.chars();
            let next = following.next();
            // `tmp.config.json` and `.tmpfoo_bar` are longer, chosen names; a
            // sentence's closing period is not part of the component.
            let continues = match next {
                Some('_' | '-') => true,
                Some('.') => following
                    .next()
                    .is_some_and(|ch| ch.is_ascii_alphanumeric()),
                _ => false,
            };
            let in_path = previous.is_some_and(is_separator) || next.is_some_and(is_separator);
            (lengths.contains(&end) && !continues && in_path).then_some((*prefix, after))
        });
        if let Some((prefix, after)) = found {
            out.push_str(prefix);
            out.push_str("<rand>");
            rest = after;
            continue;
        }
        let mut chars = rest.chars();
        out.extend(chars.next());
        rest = chars.as_str();
    }
    out
}

/// [`normalize_signature`] without the temp-directory rule, exactly as shipped
/// before it. Current signatures build on it; on its own it only reproduces
/// signatures already stored on tasks.
pub fn legacy_temp_name_normalize_signature(lowered: &str) -> String {
    let mut out = String::with_capacity(lowered.len());
    let mut chars = lowered.chars().peekable();
    let mut last_was_space = false;
    while let Some(ch) = chars.next() {
        if ch.is_ascii_alphanumeric() {
            let mut token = String::from(ch);
            while chars.peek().is_some_and(char::is_ascii_alphanumeric) {
                token.push(chars.next().unwrap_or_default());
            }
            // The token is ASCII alphanumeric, so a digit count indexes it directly.
            let digits = token.chars().take_while(char::is_ascii_digit).count();
            if digits == token.len() {
                out.push_str("<n>");
            } else if token.len() >= 7 && token.chars().all(|c| c.is_ascii_hexdigit()) {
                out.push_str("<hex>");
            } else if digits > 0 && token[digits..].chars().all(|c| c.is_ascii_alphabetic()) {
                // A measurement such as `399s` or `250ms`: keep the unit, drop the count.
                out.push_str("<n>");
                out.push_str(&token[digits..]);
            } else {
                out.push_str(&token);
            }
            last_was_space = false;
            continue;
        }
        if ch.is_whitespace() {
            if !last_was_space {
                out.push(' ');
                last_was_space = true;
            }
            continue;
        }
        out.push(ch);
        last_was_space = false;
    }
    let out = out.trim();
    if out.chars().count() <= MAX_SIGNATURE_CHARS {
        return out.to_string();
    }
    out.chars().take(MAX_SIGNATURE_CHARS).collect::<String>() + "…"
}

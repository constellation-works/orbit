use regex::Regex;
use std::path::Path;
use std::sync::OnceLock;

/// Whitespace runs collapsed and color codes dropped, so two captures of one
/// failure compare equal.
pub(in crate::executor::automation::vcs::validation) fn normalize_output(text: &str) -> String {
    static ANSI: OnceLock<Option<Regex>> = OnceLock::new();
    let text = match ANSI
        .get_or_init(|| Regex::new(r"\x1b\[[0-9;]*[A-Za-z]").ok())
        .as_ref()
    {
        Some(ansi) => ansi.replace_all(text, ""),
        None => std::borrow::Cow::Borrowed(text),
    };
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The failures a check's output names [ORB-14434]: each failed test
/// (`cargo test`'s `test <name> ... FAILED`, nextest's `FAIL [..] <name>`)
/// and each compiler or lint error at its location (`<path>:<line>:<col>`
/// with its header line). Paths under `root`, where the run happened, are
/// made relative so a base worktree and the candidate compare equal.
///
/// Required validation runs read them from the complete streams before
/// capture bounds the text (in the command runner) [ORB-15375].
pub(in crate::executor::automation::vcs::validation) fn failure_identities(
    output: &str,
    root: &Path,
) -> std::collections::BTreeSet<String> {
    static PATTERNS: OnceLock<Option<[Regex; 4]>> = OnceLock::new();
    let Some([libtest, nextest, header, location]) = PATTERNS
        .get_or_init(|| {
            Some([
                Regex::new(r"^test (\S+) \.\.\. FAILED$").ok()?,
                Regex::new(
                    r"^(?:FAIL|TIMEOUT|SIGSEGV|SIGABRT|SIGKILL|SIGBUS|LEAK-FAIL)\s*\[[^\]]*\]\s*(?:\(\s*\d+/\d+\)\s*)?(.+)$",
                )
                .ok()?,
                Regex::new(r"^(error(?:\[\w+\])?: .+)$").ok()?,
                Regex::new(r"^--> (\S+:\d+:\d+)$").ok()?,
            ])
        })
        .as_ref()
    else {
        return Default::default();
    };
    let root = format!("{}/", root.display());
    let mut identities = std::collections::BTreeSet::new();
    let mut last_header: Option<String> = None;
    for line in output.lines() {
        let line = normalize_output(line);
        if let Some(found) = libtest.captures(&line) {
            identities.insert(format!("test {}", &found[1]));
        } else if let Some(found) = nextest.captures(&line) {
            identities.insert(format!("test {}", found[1].trim()));
        } else if let Some(found) = header.captures(&line) {
            last_header = Some(found[1].to_string());
        } else if let Some(found) = location.captures(&line)
            && let Some(header) = last_header.take()
        {
            let at = found[1].strip_prefix(root.as_str()).unwrap_or(&found[1]);
            identities.insert(format!("{at}: {header}"));
        }
    }
    identities
}

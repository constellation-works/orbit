//! `DEFERRED:` notices for tests whose assertion needs a Git feature that the
//! installed `git` lacks.
//!
//! Such a test probes the installed Git itself, skips only the assertion that
//! needs the feature, and reports that skip here. Every other assertion in the
//! test runs on every Git.

use std::time::Duration;

/// Bounds the `git --version` read; it never needs longer.
const VERSION_DEADLINE: Duration = Duration::from_secs(10);

/// Write one `DEFERRED:` line naming the installed Git version, the feature it
/// lacks, the test and the assertion that was skipped.
///
/// The line goes straight to this process's stderr, past the test harness's
/// output capture, as [`report_ps_denied`](super::report_ps_denied) does, so it
/// shows in any run's output.
#[expect(
    clippy::disallowed_methods,
    reason = "git deferrals bypass libtest capture so they show with or without --nocapture"
)]
pub fn report_git_feature_deferral(test: &str, feature: &str, skipped: &str) {
    use std::io::Write;
    let version = installed_git_version();
    let _ = writeln!(
        std::io::stderr(),
        "DEFERRED: {version} lacks {feature}: {test}: {skipped} skipped"
    );
}

fn installed_git_version() -> String {
    let mut command = std::process::Command::new("git");
    command.arg("--version");
    match crate::process::run_bounded(&mut command, VERSION_DEADLINE) {
        Ok(output) if output.status.success() => {
            String::from_utf8_lossy(&output.stdout).trim().to_string()
        }
        _ => "git version unknown".to_string(),
    }
}

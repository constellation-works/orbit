//! Shared helpers for the retained API security and interleaving tests.

use axum::body::to_bytes;
use axum::response::Response;
use serde_json::Value;

use crate::api::bounded_child::{ChildLimits, is_truncated, run_bounded};

const ISOLATED_TEST_ENV: &str = "ORBIT_TEST_WEB_FIXTURE_CHILD";

/// Run the calling test's body in a child of this test binary.
///
/// An explicit-root fixture (`FixtureRuntime::from_roots`, or a global
/// `DashboardState` that opens one lazily) reads ambient authority from the
/// process environment. Inherited from a managed run, that authority can route
/// writes to the live workspace or refuse runtime construction before the
/// behavior under test runs; a temporary root is not process isolation. The
/// child starts with that authority cleared and a disposable `HOME`,
/// `USERPROFILE` and working directory; the parent's environment is untouched.
///
/// Returns `true` inside the child, where the caller runs its body, and
/// `false` in the parent once the child ran exactly that test and passed.
pub(crate) fn enter_isolated_child(module: &str, test: &str) -> bool {
    run_isolated_child(module, test, false).is_none()
}

/// [`enter_isolated_child`], with the child's stdin and stderr on a
/// pseudo-terminal, so the child looks like a person at a terminal
/// (`interactive_terminal()` is true) — the same handles an SSH `-tt` tunnel or
/// a terminal-started `orbit web serve` gives the server [ORB-23047].
#[cfg(unix)]
pub(super) fn enter_isolated_child_on_terminal(module: &str, test: &str) -> bool {
    run_isolated_child(module, test, true).is_none()
}

fn run_isolated_child(module: &str, test: &str, on_terminal: bool) -> Option<String> {
    let module = module
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(module);
    let exact_test = format!("{module}::{test}");
    if std::env::var_os(ISOLATED_TEST_ENV).is_some_and(|name| name == exact_test.as_str()) {
        return None;
    }

    let home = tempfile::tempdir().expect("isolated fixture home");
    let mut command = std::process::Command::new(std::env::current_exe().expect("test executable"));
    orbit_common::test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    command.args(["--exact", &exact_test, "--nocapture", "--test-threads=1"]);
    command
        .env(ISOLATED_TEST_ENV, &exact_test)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .current_dir(home.path());
    // Bounded in time and bytes on both routes; a stalled child or a retained
    // terminal fails here with what the child printed, never parks the parent.
    let output = run_bounded(&mut command, on_terminal, ChildLimits::ISOLATED)
        .unwrap_or_else(|failure| panic!("isolated `{exact_test}` did not finish: {failure}"));
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !is_truncated(&output.stdout) && !is_truncated(&output.stderr),
        "isolated `{exact_test}` printed more than {} bytes on a stream:\n{stdout}\n{stderr}",
        ChildLimits::ISOLATED.output_limit
    );
    assert!(
        output.status.success(),
        "isolated `{exact_test}` failed:\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("test result: ok. 1 passed;"),
        "the isolated child must run `{exact_test}` itself, not filter it out:\n{stdout}"
    );
    Some(stdout)
}

/// Refuse an explicit-root fixture outside [`enter_isolated_child`], so a new
/// test cannot silently build one with the launching process's authority.
pub(super) fn assert_isolated_child() {
    assert!(
        std::env::var_os(ISOLATED_TEST_ENV).is_some(),
        "explicit-root web fixtures must run through `enter_isolated_child`"
    );
}

pub(super) async fn body_json(response: Response) -> Value {
    let bytes = to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read response body");
    serde_json::from_slice(&bytes).expect("json response")
}

pub(super) fn write_lines(path: &std::path::Path, lines: &[String]) {
    let mut content = String::new();
    for line in lines {
        content.push_str(line);
        content.push('\n');
    }
    std::fs::write(path, content).expect("write fixture");
}

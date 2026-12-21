use regex::Regex;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::OnceLock;

use crate::executor::automation::vcs::validation::command::ValidationSummary;

/// The key Orbit adds to a candidate run's reported selection to hand a base
/// run only the tests the candidate failed [ORB-15328]. A command that honours
/// it runs just those tests within the selection and reports the selection it
/// was handed, key included.
pub(super) const FAILING_TESTS_KEY: &str = "failing_tests";

/// `selection` with [`FAILING_TESTS_KEY`] naming the tests to replay on the
/// base, or `None` when the candidate run reported no selection or a failure
/// it names is not a test a run can be handed by name.
pub(in crate::executor::automation::vcs::validation) fn failing_tests_selection(
    selection: Option<&Value>,
    failures: &BTreeSet<String>,
    claimed: &[String],
) -> Option<Value> {
    let Some(Value::Object(selection)) = selection else {
        return None;
    };
    let mut tests = failing_tests(failures)?;
    // A test the reviewer named must be in the base's output, so it is
    // replayed too.
    let claimed = claimed
        .iter()
        .map(|failure| failure.trim())
        .map(|failure| failure.strip_prefix("test ").unwrap_or(failure))
        .filter(|name| test_id(name));
    tests.extend(claimed.map(str::to_string));
    let mut narrowed = selection.clone();
    narrowed.insert(FAILING_TESTS_KEY.to_string(), json!(tests));
    Some(Value::Object(narrowed))
}

/// The tests to replay for `failures`, in `failure_identities` form without
/// the `test ` prefix: nextest's `<binary-id> <test>` or a bare libtest name.
/// `None` when there are none, or one failure is not such a test.
fn failing_tests(failures: &BTreeSet<String>) -> Option<BTreeSet<String>> {
    let names = failures
        .iter()
        .map(|failure| failure.strip_prefix("test ").filter(|name| test_id(name)))
        .collect::<Option<Vec<_>>>()?;
    // nextest also echoes each failed test's libtest line, whose bare name
    // the qualified identity already covers.
    let qualified = names
        .iter()
        .filter_map(|name| name.split_once(' ').map(|(_, test)| test))
        .collect::<BTreeSet<_>>();
    let tests = names
        .into_iter()
        .filter(|name| name.contains(' ') || !qualified.contains(name))
        .map(str::to_string)
        .collect::<BTreeSet<_>>();
    (!tests.is_empty()).then_some(tests)
}

/// Whether `name` is a test a runner can be handed by name: an optional
/// nextest binary id (`crate`, `crate::target`, `crate::bin/name`), then a
/// Rust test path.
fn test_id(name: &str) -> bool {
    static PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
    PATTERN
        .get_or_init(|| {
            Regex::new(
                r"^(?:[A-Za-z0-9_-]+(?:::[A-Za-z0-9_./-]+)? )?[A-Za-z0-9_]+(?:::[A-Za-z0-9_]+)*$",
            )
            .ok()
        })
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(name))
}

/// A narrowed replay must prove every requested identity actually executed.
/// Qualified requests match the binary as well as the test; bare libtest
/// requests match that exact test path in any binary. Counts alone cannot
/// distinguish a missing requested test from an unrelated executed one.
pub(in crate::executor::automation::vcs::validation) fn replay_coverage(
    selection: &Value,
    summary: &ValidationSummary,
) -> Option<String> {
    let requested = selection.get(FAILING_TESTS_KEY)?;
    let Some(tests) = requested.as_array().filter(|tests| !tests.is_empty()) else {
        return Some("the failing-test selection is malformed or empty".into());
    };
    let Some(executed) = &summary.executed_tests else {
        return Some("the replay reported no executed-test identity proof".into());
    };
    if executed.is_empty()
        || executed.iter().any(|test| !test_id(test))
        || summary
            .tests_run
            .is_none_or(|count| count < executed.len() as u64)
    {
        return Some("the replay's executed-test identity proof is empty or malformed".into());
    }
    for test in tests {
        let Some(test) = test.as_str().filter(|test| test_id(test)) else {
            return Some("the failing-test selection contains a malformed identity".into());
        };
        if !executed.contains(test)
            && (test.contains(' ')
                || !executed
                    .iter()
                    .any(|ran| ran.split_once(' ').is_some_and(|(_, name)| name == test)))
        {
            return Some(format!(
                "the replay did not execute requested test `{test}`"
            ));
        }
    }
    None
}

//! Admission: combinatorial attribution/safety checks for the private CI
//! boundary, which public engine fixtures cannot supply scripted logs to.

use orbit_types::workflow::{BoundCiDiagnosticUnit, CiFailureRow, CiStepAttribution};
use serde_json::{Value, json};

use crate::executor::automation::ci::investigate::bound_diagnostic;
use crate::executor::automation::ci::query::bounded_run_log;

fn failure_fixture(value: Value) -> CiFailureRow {
    serde_json::from_value(value).expect("failure fixture")
}

#[test]
fn nextest_regions_bind_only_complete_evidence_to_the_known_failed_step() {
    let prefix = "CI\tTests\t";
    let padding = format!("{prefix}PASS [ 0.001s] suite passing_test\n").repeat(32_768);
    // The runner closes its printed command display before emitting test output.
    let raw = format!(
        "{prefix}##[group]Run cargo nextest run\n{prefix}##[endgroup]\n{padding}{prefix}FAIL [ 0.123s] suite failing_test\n{prefix}──────── STDERR ────────\n{prefix}thread 'failing_test' panicked at tests/sample.rs:12:3:\n{prefix}expected a completed operation\n{padding}{prefix}##[error]Process completed with exit code 100.\n"
    );
    let log = bounded_run_log(&raw, 128);
    let failure = failure_fixture(
        json!({"failed_jobs": [{"name": "CI", "failed_steps": [{"name": "Tests"}]}]}),
    );
    let unit =
        bound_diagnostic(&log, &failure, 42).expect("mid-log regions bind to the failed step");
    let regions = unit
        .as_failure_regions()
        .expect("nextest regions bind as FailureRegions");
    assert_eq!(regions.job_id, 42);
    assert_eq!(regions.step, "Tests");
    assert!(regions.text.contains("expected a completed operation"));
    assert!(regions.byte_ranges.as_ref().is_some_and(|r| !r.is_empty()));
    let wire = unit.to_json();
    assert_eq!(wire["kind"], "runner_failure_regions");
    assert_eq!(wire["complete"], false);
    assert_eq!(wire["job_id"], 42);
    assert_eq!(wire["step"], "Tests");
    assert!(wire["byte_ranges"].as_array().is_some());
    for flag in ["command_complete", "selection_complete"] {
        let mut incomplete = log.clone();
        incomplete.failure_regions.as_mut().unwrap()[flag] = json!(false);
        assert!(
            bound_diagnostic(&incomplete, &failure, 42).is_none(),
            "incomplete {flag} is not actionable CI evidence"
        );
    }
    for (label, mutate) in [
        (
            "omission sum mismatch",
            Box::new(|r: &mut serde_json::Value| r["command_bytes"] = json!(1))
                as Box<dyn Fn(&mut serde_json::Value)>,
        ),
        (
            "assertions exceed omitted",
            Box::new(|r| r["assertion_payload_omitted_bytes"] = json!(u64::MAX)),
        ),
        (
            "zero anchors",
            Box::new(|r| r["failure_anchor_count"] = json!(0)),
        ),
        (
            "returned_bytes mismatch",
            Box::new(|r| r["returned_bytes"] = json!(0)),
        ),
    ] {
        let mut contradictory = log.clone();
        mutate(contradictory.failure_regions.as_mut().unwrap());
        assert!(
            bound_diagnostic(&contradictory, &failure, 42).is_none(),
            "contradictory failure regions ({label}) must not bind"
        );
    }
    let other = failure_fixture(
        json!({"failed_jobs": [{"name": "Other", "failed_steps": [{"name": "Tests"}]}]}),
    );
    assert!(
        bound_diagnostic(&log, &other, 42).is_none(),
        "regions must not borrow another job's identity"
    );
    let wrong_job_id = failure_fixture(json!({
        "job_id": 99,
        "failed_jobs": [{"job_id": 42, "name": "CI", "failed_steps": [{"name": "Tests"}]}],
    }));
    assert!(
        bound_diagnostic(&log, &wrong_job_id, 42).is_none(),
        "mismatched row job_id must not bind"
    );
    let wrong_entry_job_id = failure_fixture(json!({
        "failed_jobs": [{"job_id": 99, "name": "CI", "failed_steps": [{"name": "Tests"}]}],
    }));
    assert!(
        bound_diagnostic(&log, &wrong_entry_job_id, 42).is_none(),
        "mismatched failed_jobs entry job_id must not bind"
    );
    let two_jobs = failure_fixture(json!({
        "failed_jobs": [
            {"name": "CI", "failed_steps": [{"name": "Tests"}]},
            {"name": "Lint", "failed_steps": [{"name": "Clippy"}]},
        ],
    }));
    assert!(
        bound_diagnostic(&log, &two_jobs, 42).is_none(),
        "multiple failed jobs must not bind one diagnostic unit"
    );
    let two_steps = failure_fixture(json!({
        "failed_jobs": [{
            "name": "CI",
            "failed_steps": [{"name": "Tests"}, {"name": "Check"}],
        }],
    }));
    assert!(
        bound_diagnostic(&log, &two_steps, 42).is_none(),
        "multiple failed steps must not bind one diagnostic unit"
    );
    let wrong_step = failure_fixture(
        json!({"failed_jobs": [{"name": "CI", "failed_steps": [{"name": "Clippy"}]}]}),
    );
    assert!(
        bound_diagnostic(&log, &wrong_step, 42).is_none(),
        "mismatched step must not bind"
    );
    let conflicting = raw.replacen("CI\tTests\tPASS", "Other\tTests\tPASS", 1);
    let conflicting = bounded_run_log(&conflicting, 128);
    assert!(
        bound_diagnostic(&conflicting, &failure, 42).is_none(),
        "omitted lines must not hide conflicting command attribution"
    );
    let mut raw_job = bounded_run_log(&raw.replace(prefix, ""), 128);
    raw_job.source = orbit_tools::github_cli::SOURCE_JOB_API_LOG.to_string();
    assert!(bound_diagnostic(&raw_job, &failure, 42).is_some());
    let ambiguous = format!(
        "##[group]Run earlier\n##[endgroup]\n##[error]Process completed with exit code 1.\n{}",
        raw.replace(prefix, "")
    );
    let mut ambiguous = bounded_run_log(&ambiguous, 128);
    ambiguous.source = orbit_tools::github_cli::SOURCE_JOB_API_LOG.to_string();
    assert!(
        ambiguous.failure_regions.is_some(),
        "raw multi-command failures remain available to a human"
    );
    assert!(
        bound_diagnostic(&ambiguous, &failure, 42).is_none(),
        "raw logs cannot attribute multiple failed commands to one known step"
    );

    let command = [
        "##[group]Run cargo test",
        "##[endgroup]",
        "error: test failed",
        "##[error]Process completed with exit code 101.",
    ];
    let named_raw = command
        .iter()
        .map(|line| format!("CI\tTests\t2026-10-10T06:37:01Z {line}\n"))
        .collect::<String>();
    let cmd_failure = failure_fixture(json!({
        "job_id": 42,
        "failed_jobs": [{"job_id": 42, "name": "CI", "failed_steps": [{"name": "Tests"}]}],
    }));
    let named_log = bounded_run_log(&named_raw, 4096);
    let named = bound_diagnostic(&named_log, &cmd_failure, 42).expect("complete command binds");
    let BoundCiDiagnosticUnit::RunnerCommand(cmd) = &named else {
        panic!("expected RunnerCommand variant");
    };
    assert_eq!(cmd.job_id, 42);
    assert_eq!(cmd.step, "Tests");
    assert_eq!(cmd.step_attribution, None);
    assert_eq!(cmd.returned_bytes, Some(cmd.text.len() as u64));
    let cmd_wire = named.to_json();
    assert_eq!(cmd_wire["kind"], "runner_command");
    assert_eq!(cmd_wire["complete"], true);
    assert!(cmd_wire.get("step_attribution").is_none());
    assert_eq!(cmd_wire["job_id"], 42);
    assert_eq!(cmd_wire["step"], "Tests");

    let unattr_raw = command
        .iter()
        .map(|line| format!("CI\tUNKNOWN STEP\t2026-10-10T06:37:01Z {line}\n"))
        .collect::<String>();
    let unattr_log = bounded_run_log(&unattr_raw, 4096);
    let unattr = bound_diagnostic(&unattr_log, &cmd_failure, 42)
        .expect("unattributed command binds to sole step");
    assert_eq!(
        unattr.step_attribution(),
        Some(&CiStepAttribution::Unattributed)
    );
    assert_eq!(unattr.to_json()["step_attribution"], "unattributed");
}

//! The failing-job warning's reads: `/api/jobs` reports each job's failure
//! streak and `/api/jobs/failure-streaks` returns the jobs at or above
//! the fixed warning threshold, in isolated children.

use chrono::{Duration, Utc};
use orbit_types::workflow::JobRunState;
use serde_json::{Value, json};

use super::support::{Fixture, Server, isolated, json_ok};

const RUNNABLE_WORKFLOW: &str = "  state: enabled\n  kind: workflow\n";

const DISABLED_WORKFLOW: &str = "  state: disabled\n  kind: workflow\n";

const SUBROUTINE: &str = "  state: enabled\n  kind: subroutine\n";

const DELIVERY_WORKFLOW: &str =
    "  state: enabled\n  kind: workflow\n  task_delivery:\n    modes: [local]\n";

/// Seed `states` as `job`'s finished runs, oldest first, ending now.
fn seed_runs(
    fixture: &Fixture,
    job: &str,
    states: &[JobRunState],
) -> Vec<orbit_types::workflow::JobRun> {
    let now = Utc::now();
    let mut runs = Vec::new();
    for (index, state) in states.iter().enumerate() {
        let mut run = fixture.seed_run(&format!("{job}-{index}"), job, *state);
        let at = now - Duration::minutes((states.len() - index) as i64);
        run.created_at = at;
        run.started_at = Some(at);
        run.finished_at = Some(at);
        fixture.save_run(&run);
        runs.push(run);
    }
    runs
}

fn seed_fixture(fixture: &Fixture) {
    use JobRunState::{Cancelled, Failed, Success};
    fixture.job("broken");
    fixture.job("flaky");
    fixture.job("healthy");
    // Six failures in a row, one of them an operator cancel that is skipped.
    seed_runs(
        fixture,
        "broken",
        &[
            Success, Failed, Failed, Cancelled, Failed, Failed, Failed, Failed,
        ],
    );
    // Two failures after a success: a streak, but below the default threshold.
    seed_runs(fixture, "flaky", &[Failed, Success, Failed, Failed]);
    seed_runs(fixture, "healthy", &[Failed, Failed, Success]);
}

#[test]
fn failure_streaks_list_the_jobs_at_the_default_threshold() {
    isolated(
        "job_failure_streaks::failure_streaks_list_the_jobs_at_the_default_threshold",
        || {
            let fixture = Fixture::new();
            seed_fixture(&fixture);
            let server = fixture.server(false);

            let page = json_ok(server.get("/api/jobs/failure-streaks?workspace=ws_http_fixture"));
            assert_eq!(page["threshold"], 5);
            let failing = page["failing"].as_array().unwrap();
            assert_eq!(failing.len(), 1, "{page}");
            assert_eq!(failing[0]["job_id"], "broken");
            assert_eq!(failing[0]["count"], 6);
            assert_eq!(failing[0]["latest_run_id"], "broken-7");
            assert_eq!(failing[0]["truncated"], false);

            let jobs = json_ok(server.get("/api/jobs?workspace=ws_http_fixture"));
            let streak = |name: &str| -> Value {
                jobs.as_array()
                    .unwrap()
                    .iter()
                    .find(|job| job["job_id"] == name)
                    .unwrap_or_else(|| panic!("{name} missing from {jobs}"))["failure_streak"]
                    .clone()
            };
            assert_eq!(streak("broken")["count"], 6);
            assert_eq!(
                streak("flaky")["count"],
                2,
                "below the threshold, still reported"
            );
            assert!(streak("healthy").is_null());
        },
    );
}

#[test]
fn non_runnable_jobs_are_hidden_from_the_failing_badge_and_report_runnability() {
    isolated(
        "job_failure_streaks::non_runnable_jobs_are_hidden_from_the_failing_badge_and_report_runnability",
        || {
            let fixture = Fixture::new();
            seed_fixture(&fixture);
            // A delivery pipeline: server reports it not manual-runnable, so
            // its streak must not count toward the catalogue-only badge.
            fixture.job("task_pr_pipeline");
            seed_runs(
                &fixture,
                "task_pr_pipeline",
                &[
                    JobRunState::Failed,
                    JobRunState::Failed,
                    JobRunState::Failed,
                    JobRunState::Failed,
                    JobRunState::Failed,
                    JobRunState::Failed,
                ],
            );
            let server = fixture.server(true);

            let page = json_ok(server.get("/api/jobs/failure-streaks?workspace=ws_http_fixture"));
            let failing = page["failing"].as_array().unwrap();
            assert_eq!(failing.len(), 1, "{page}");
            assert_eq!(failing[0]["job_id"], "broken");

            // The manual run route refuses the same job the catalogue hides.
            let refused = server.send(
                "POST",
                "/api/jobs/task_pr_pipeline/run?workspace=ws_http_fixture",
                json!({}),
            );
            assert!(!refused.status().is_success(), "{}", refused.status());

            let jobs = json_ok(server.get("/api/jobs?workspace=ws_http_fixture"));
            let field = |name: &str, key: &str| -> Value {
                jobs.as_array()
                    .unwrap()
                    .iter()
                    .find(|job| job["job_id"] == name)
                    .unwrap_or_else(|| panic!("{name} missing from {jobs}"))[key]
                    .clone()
            };
            assert_eq!(field("broken", "manual_runnable"), true);
            assert_eq!(field("broken", "supports_no_input_submission"), true);
            assert_eq!(field("task_pr_pipeline", "manual_runnable"), false);
            assert_eq!(
                field("task_pr_pipeline", "supports_no_input_submission"),
                false
            );
        },
    );
}

/// Both job surfaces claim agreement only for what was read: a 26-run streak
/// whose oldest, uninspected run failed differently agrees only in its newest
/// 25, and a lone failure with no recorded error is unknown.
#[test]
fn failure_streaks_claim_agreement_only_for_inspected_runs() {
    isolated(
        "job_failure_streaks::failure_streaks_claim_agreement_only_for_inspected_runs",
        || {
            use super::support::{run_step, save_record_step};
            use orbit_types::workflow::JobTargetType;
            let fixture = Fixture::new();
            fixture.job("long");
            fixture.job("silent");
            let mut states = vec![JobRunState::Success];
            states.extend([JobRunState::Failed; 26]);
            let runs = seed_runs(&fixture, "long", &states);
            for (index, run) in runs.iter().enumerate().skip(1) {
                let mut step = run_step(JobTargetType::Activity, "review", JobRunState::Failed);
                step.error_message = Some(if index == 1 {
                    "disk full on the runner".to_string()
                } else {
                    format!("[provider_capacity] retry {index}")
                });
                save_record_step(&fixture, run, &step);
            }
            seed_runs(
                &fixture,
                "silent",
                &[JobRunState::Success, JobRunState::Failed],
            );
            let server = fixture.server(false);

            let page = json_ok(server.get("/api/jobs/failure-streaks?workspace=ws_http_fixture"));
            let long = page["failing"]
                .as_array()
                .unwrap()
                .iter()
                .find(|streak| streak["job_id"] == "long")
                .cloned()
                .unwrap_or_else(|| panic!("long missing from {page}"));
            assert_eq!(long["count"], 26, "{long}");
            assert_eq!(long["same_error"], false, "{long}");
            assert_eq!(long["error_agreement"], "partial", "{long}");
            assert_eq!(long["errors_inspected"], 25, "{long}");

            let jobs = json_ok(server.get("/api/jobs?workspace=ws_http_fixture"));
            let streak = |name: &str| -> Value {
                jobs.as_array()
                    .unwrap()
                    .iter()
                    .find(|job| job["job_id"] == name)
                    .unwrap_or_else(|| panic!("{name} missing from {jobs}"))["failure_streak"]
                    .clone()
            };
            assert_eq!(streak("long")["error_agreement"], "partial");
            assert_eq!(streak("long")["same_error"], false);
            let silent = streak("silent");
            assert_eq!(silent["count"], 1, "{silent}");
            assert_eq!(silent["latest_error"], Value::Null, "{silent}");
            assert_eq!(silent["same_error"], false, "{silent}");
            assert_eq!(silent["error_agreement"], "unknown", "{silent}");
        },
    );
}

#[test]
fn failed_steps_without_errors_do_not_establish_agreement() {
    isolated(
        "job_failure_streaks::failed_steps_without_errors_do_not_establish_agreement",
        || {
            use super::support::{run_step, save_record_step};
            use orbit_types::workflow::JobTargetType;
            let fixture = Fixture::new();
            fixture.job("silent-steps");
            for run in seed_runs(&fixture, "silent-steps", &[JobRunState::Failed; 5]) {
                let mut step = run_step(JobTargetType::Activity, "review", JobRunState::Failed);
                step.started_at = run.started_at;
                step.finished_at = run.finished_at;
                save_record_step(&fixture, &run, &step);
            }
            let server = fixture.server(false);
            let page = json_ok(server.get("/api/jobs/failure-streaks?workspace=ws_http_fixture"));
            let failing = &page["failing"][0];
            let jobs = json_ok(server.get("/api/jobs?workspace=ws_http_fixture"));
            let streak = &jobs
                .as_array()
                .unwrap()
                .iter()
                .find(|job| job["job_id"] == "silent-steps")
                .unwrap()["failure_streak"];
            for result in [failing, streak] {
                assert_eq!(result["job_id"], "silent-steps");
                assert_eq!(result["count"], 5);
                assert_eq!(result["latest_error"], Value::Null);
                assert_eq!(result["error_agreement"], "unknown");
                assert_eq!(result["same_error"], false);
            }
        },
    );
}

#[test]
fn manual_run_route_refuses_subroutine_jobs() {
    isolated(
        "job_failure_streaks::manual_run_route_refuses_subroutine_jobs",
        || {
            let fixture = Fixture::new();
            let dir = fixture.global.join("resources/jobs");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(
                dir.join("sub_fixture.yaml"),
                "schemaVersion: 2\nkind: Job\nmetadata:\n  name: sub_fixture\nspec:\n  state: enabled\n  kind: subroutine\n  steps:\n    - id: nap\n      spec:\n        type: deterministic\n        action: sleep\n        config: {}\n",
            )
            .unwrap();
            let server = fixture.server(true);
            let refused = server.send(
                "POST",
                "/api/jobs/sub_fixture/run?workspace=ws_http_fixture",
                json!({}),
            );
            let status = refused.status().as_u16();
            let body: Value = refused.json().unwrap();
            assert!(status >= 400, "{status} {body}");
            assert!(
                body.to_string()
                    .contains("declares `kind: subroutine` and cannot be run directly"),
                "{body}"
            );
        },
    );
}

/// Write one layer's definition of `name` under `dir`: a single no-op step,
/// with `spec` (two-space indented `spec:` keys) as the only layer difference.
fn write_job_layer(dir: &std::path::Path, name: &str, spec: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join(format!("{name}.yaml")),
        format!(
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: {name}\nspec:\n{spec}  steps:\n    - id: nap\n      default_input:\n        seconds: 0\n      spec:\n        type: deterministic\n        action: sleep\n        config: {{}}\n"
        ),
    )
    .unwrap();
}

/// Post a no-input run of `job` through the manual run route.
fn post_no_input_run(server: &Server, job: &str) -> (u16, Value) {
    let response = server.send(
        "POST",
        &format!("/api/jobs/{job}/run?workspace=ws_http_fixture"),
        json!({}),
    );
    let status = response.status().as_u16();
    (status, response.json().unwrap())
}

fn assert_refused(status: u16, body: &Value, reason: &str) {
    assert!(status >= 400, "{status} {body}");
    assert!(body.to_string().contains(reason), "{body}");
}

fn assert_admitted(status: u16, body: &Value, job: &str) {
    assert!((200..300).contains(&status), "{status} {body}");
    assert_eq!(body["job_id"], job, "{body}");
    assert!(body["run_id"].is_string(), "{body}");
}

// The no-input route judges the definition execution loads (global before
// workspace), so a layer the display catalog prefers cannot decide admission.

#[test]
fn no_input_run_refuses_global_delivery_shadowed_by_workspace_subroutine() {
    isolated(
        "job_failure_streaks::no_input_run_refuses_global_delivery_shadowed_by_workspace_subroutine",
        || {
            let fixture = Fixture::new();
            write_job_layer(
                &fixture.global.join("resources/jobs"),
                "shadowed_delivery",
                DELIVERY_WORKFLOW,
            );
            write_job_layer(
                &fixture.work.join("resources/jobs"),
                "shadowed_delivery",
                SUBROUTINE,
            );
            let server = fixture.server(true);
            let (status, body) = post_no_input_run(&server, "shadowed_delivery");
            assert_refused(status, &body, "requires task input or a delivery window");
        },
    );
}

#[test]
fn no_input_run_refuses_global_delivery_shadowed_by_workspace_runnable_workflow() {
    isolated(
        "job_failure_streaks::no_input_run_refuses_global_delivery_shadowed_by_workspace_runnable_workflow",
        || {
            let fixture = Fixture::new();
            write_job_layer(
                &fixture.global.join("resources/jobs"),
                "shadowed_delivery",
                DELIVERY_WORKFLOW,
            );
            write_job_layer(
                &fixture.work.join("resources/jobs"),
                "shadowed_delivery",
                RUNNABLE_WORKFLOW,
            );
            let server = fixture.server(true);
            let (status, body) = post_no_input_run(&server, "shadowed_delivery");
            assert_refused(status, &body, "requires task input or a delivery window");
        },
    );
}

#[test]
fn no_input_run_refuses_global_disabled_shadowed_by_workspace_runnable_workflow() {
    isolated(
        "job_failure_streaks::no_input_run_refuses_global_disabled_shadowed_by_workspace_runnable_workflow",
        || {
            let fixture = Fixture::new();
            write_job_layer(
                &fixture.global.join("resources/jobs"),
                "shadowed_disabled",
                DISABLED_WORKFLOW,
            );
            write_job_layer(
                &fixture.work.join("resources/jobs"),
                "shadowed_disabled",
                RUNNABLE_WORKFLOW,
            );
            let server = fixture.server(true);
            let (status, body) = post_no_input_run(&server, "shadowed_disabled");
            assert_refused(status, &body, "is disabled");
        },
    );
}

#[test]
fn no_input_run_admits_global_runnable_shadowed_by_workspace_disabled_workflow() {
    isolated(
        "job_failure_streaks::no_input_run_admits_global_runnable_shadowed_by_workspace_disabled_workflow",
        || {
            let fixture = Fixture::new();
            write_job_layer(
                &fixture.global.join("resources/jobs"),
                "shared_nap",
                RUNNABLE_WORKFLOW,
            );
            write_job_layer(
                &fixture.work.join("resources/jobs"),
                "shared_nap",
                DISABLED_WORKFLOW,
            );
            let server = fixture.server(true);
            let (status, body) = post_no_input_run(&server, "shared_nap");
            assert_admitted(status, &body, "shared_nap");
        },
    );
}

#[test]
fn no_input_run_admits_global_runnable_shadowed_by_workspace_delivery_workflow() {
    isolated(
        "job_failure_streaks::no_input_run_admits_global_runnable_shadowed_by_workspace_delivery_workflow",
        || {
            let fixture = Fixture::new();
            write_job_layer(
                &fixture.global.join("resources/jobs"),
                "shared_nap",
                RUNNABLE_WORKFLOW,
            );
            write_job_layer(
                &fixture.work.join("resources/jobs"),
                "shared_nap",
                DELIVERY_WORKFLOW,
            );
            let server = fixture.server(true);
            let (status, body) = post_no_input_run(&server, "shared_nap");
            assert_admitted(status, &body, "shared_nap");
        },
    );
}

// The act council needs the task holding its request in `task_ids`; an
// empty submission could only fail in its `seat` step, so the no-input
// route refuses it by name even as an otherwise runnable workflow.
#[test]
fn no_input_run_refuses_act_council_pipeline() {
    isolated(
        "job_failure_streaks::no_input_run_refuses_act_council_pipeline",
        || {
            let fixture = Fixture::new();
            write_job_layer(
                &fixture.global.join("resources/jobs"),
                "act_council_pipeline",
                RUNNABLE_WORKFLOW,
            );
            let server = fixture.server(true);
            let (status, body) = post_no_input_run(&server, "act_council_pipeline");
            assert_refused(status, &body, "requires task input or a delivery window");
            assert!(body.get("run_id").is_none(), "{body}");
            let jobs = json_ok(server.get("/api/jobs?workspace=ws_http_fixture"));
            let council = jobs
                .as_array()
                .unwrap()
                .iter()
                .find(|job| job["job_id"] == "act_council_pipeline")
                .unwrap();
            assert_eq!(council["manual_runnable"], false);
            assert_eq!(council["supports_no_input_submission"], false);
        },
    );
}

#[test]
fn no_input_run_admits_task_pilot_pipeline() {
    isolated(
        "job_failure_streaks::no_input_run_admits_task_pilot_pipeline",
        || {
            let fixture = Fixture::new();
            write_job_layer(
                &fixture.global.join("resources/jobs"),
                "task_pilot_pipeline",
                RUNNABLE_WORKFLOW,
            );
            let server = fixture.server(true);
            let (status, body) = post_no_input_run(&server, "task_pilot_pipeline");
            assert_admitted(status, &body, "task_pilot_pipeline");
        },
    );
}

#[test]
fn no_input_run_reports_unset_env_pass_and_crew_env_warnings() {
    isolated(
        "job_failure_streaks::no_input_run_reports_unset_env_pass_and_crew_env_warnings",
        || {
            const UNSET_PASS: &str = "FIXTURE_HTTP_JOB_UNSET_PASS";
            const CREW_SOURCE: &str = "FIXTURE_HTTP_JOB_CREW_SOURCE";

            let fixture = Fixture::new();
            write_job_layer(
                &fixture.global.join("resources/jobs"),
                "notice_http_job",
                RUNNABLE_WORKFLOW,
            );
            std::fs::write(
                fixture.global.join("config.toml"),
                format!(
                    "[execution.env]\npass = [\"HOME\", \"PATH\", \"CLAUDE_CODE_OAUTH_TOKEN\", \"{UNSET_PASS}\"]\n\n\
                     [workflow]\ndefault_crew = \"http-credits\"\n\n\
                     [crews.http-credits]\nprovider = \"codex\"\nmodel = \"gpt-6-sol\"\nenv = [\"OPENAI_API_KEY={CREW_SOURCE}\"]\n"
                ),
            )
            .unwrap();

            // 1. Both variables unset: HTTP receipt carries both warning lines
            // and no drain/ship notices.
            {
                let _env = orbit_common::test_env::scoped([
                    ("CLAUDE_CODE_OAUTH_TOKEN", Some("fixture-worker-token")),
                    (UNSET_PASS, None),
                    (CREW_SOURCE, None),
                ]);
                let server = fixture.server(true);
                let (status, body) = post_no_input_run(&server, "notice_http_job");
                assert_admitted(status, &body, "notice_http_job");
                let warnings: Vec<&str> = body["warning"]
                    .as_str()
                    .expect("HTTP job start carries warning")
                    .lines()
                    .collect();
                assert_eq!(warnings.len(), 2, "{body}");
                assert!(
                    warnings[0].contains(UNSET_PASS) && warnings[0].contains("execution.env.pass"),
                    "{body}"
                );
                assert!(
                    warnings[1].contains("http-credits") && warnings[1].contains(CREW_SOURCE),
                    "{body}"
                );
                assert!(
                    body.get("note").is_none()
                        && body.get("resource_throttle").is_none()
                        && body.get("validation_env_warning").is_none(),
                    "HTTP job start carries only missing-environment warnings: {body}"
                );
            }

            // 2. Both variables set: `warning` is omitted from the HTTP receipt.
            {
                let _env = orbit_common::test_env::scoped([
                    ("CLAUDE_CODE_OAUTH_TOKEN", Some("fixture-worker-token")),
                    (UNSET_PASS, Some("fixture-pass-value")),
                    (CREW_SOURCE, Some("fixture-crew-value")),
                ]);
                let server = fixture.server(true);
                let (status, body) = post_no_input_run(&server, "notice_http_job");
                assert_admitted(status, &body, "notice_http_job");
                assert!(
                    body.get("warning").is_none(),
                    "clean HTTP job start omits warning: {body}"
                );
            }
        },
    );
}

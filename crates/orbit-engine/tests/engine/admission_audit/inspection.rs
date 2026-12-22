use orbit_common::process::shell::quote_posix_arg;
use orbit_common::test_env::{assert_child_test_passed, run_child_test};
use orbit_engine::{DispatchError, execute_job_with_resume, load_activity_asset};
use orbit_types::workflow::JobScheduleState;
use orbit_types::workflow::activity_job::{
    ActivityV2Spec, BackoffStrategy, JobKind, JobV2, JobV2Step, JobV2StepBody, RetrySpec,
    TargetStep, V2AuditEventKind,
};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::tempdir;

use super::cli_support::{TestHost, persisted_writer, write_executable};

const STUB_GIT_DIR_ENV: &str = "ORBIT_TEST_INSPECTION_STUB_GIT_DIR";

const SLOW_COPY_CHILD: &str =
    "admission_audit::inspection::slow_full_ancestry_copy_outlasts_the_local_deadline";

const FETCH_TIMEOUT_HOLD_CHILD: &str =
    "admission_audit::inspection::bounded_fetch_timeout_holds_pilot_step_without_retry_or_recovery";

const KILLED_LOOKUP_CHILD: &str =
    "admission_audit::inspection::a_commit_lookup_killed_by_a_signal_stays_retryable";

const TRANSIENT_ANCESTRY_CHILD: &str =
    "admission_audit::inspection::transient_ancestry_failures_retry_at_task_pilot";

const KILL_VERIFY_MARKER: &str = "kill-verify";

const LOG_STDERR_MARKER: &str = "log-stderr";

const LOG_CODE_MARKER: &str = "log-code";

const LOG_KILL_MARKER: &str = "log-kill";

const LOG_CALLS_MARKER: &str = "log-calls";

/// A full object id that no repository in these tests holds.
const MISSING_PARENT_OBJECT: &str = "b5d332c3e84e74657b80124823cbc406cb74b89d";

fn retried_task_pilot_job(max_attempts: u32) -> JobV2 {
    let asset = load_activity_asset(include_str!(
        "../../../../orbit-core/assets/activities/task_pilot.yaml"
    ))
    .expect("task_pilot asset");
    assert_eq!(asset.name, "task_pilot");
    let ActivityV2Spec::AgentLoop(spec) = asset.spec.spec.clone() else {
        panic!("task_pilot is an agent loop");
    };
    assert_eq!(asset.spec.fs_profile.as_deref(), Some("reviewer"));

    JobV2 {
        schema_version: 2,
        state: JobScheduleState::Enabled,
        owns_task_worktree: false,
        checkout: None,
        task_delivery: None,
        default_input: None,
        recovery_activity: None,
        resolved_recovery_activity: None,
        failure_activity: None,
        resolved_failure_activity: None,
        final_recovery_activity: None,
        resolved_final_recovery_activity: None,
        steering_gate: None,
        max_active_runs: 1,
        kind: JobKind::Workflow,
        expire_when: None,
        steps: vec![JobV2Step {
            id: "pilot".to_string(),
            stage: None,
            when: None,
            retry: Some(RetrySpec {
                max_attempts,
                initial_backoff_ms: 1,
                backoff_cap_ms: 1,
                backoff_strategy: BackoffStrategy::Linear,
            }),
            recovery_activity: None,
            resolved_recovery_activity: None,
            wait_until: None,
            expire_when: None,
            reuse_when: None,
            require_result: None,
            body: JobV2StepBody::Target(TargetStep {
                spec: ActivityV2Spec::AgentLoop(spec),
                activity_name: Some("task_pilot".to_string()),
                input_schema_json: Some(asset.spec.input_schema_json.clone()),
                fs_profile: asset.spec.fs_profile.clone(),
                default_input: None,
                timeout_seconds: 0,
            }),
        }],
    }
}

/// [ORB-14091] A task-pilot dispatch configured to retry still stops after
/// the first attempt when `inspection_revision` is a 7-character id. The
/// provider is not started.
#[test]
fn short_inspection_revision_fails_a_retried_task_pilot_once() {
    if !super::run_isolated(concat!(
        module_path!(),
        "::short_inspection_revision_fails_a_retried_task_pilot_once"
    )) {
        return;
    }

    let temp = tempdir().expect("tempdir");
    let workspace = temp.path().join("workspace");
    fs::create_dir(&workspace).expect("workspace");
    let calls = temp.path().join("provider-calls");
    let script = temp.path().join("claude");
    write_executable(
        &script,
        &format!(
            "#!/bin/sh\nprintf x >> '{}'\ncat > /dev/null\nprintf '%s\\n' '{{\"schemaVersion\":1,\"status\":\"success\",\"result\":{{}},\"error\":null}}'\n",
            calls.display()
        ),
    );
    let job = retried_task_pilot_job(3);
    let audit = persisted_writer(
        &temp.path().join("audit"),
        "job-short-inspection",
        "claude:test",
    );
    let host = TestHost::with_command(script.display().to_string());
    let error = execute_job_with_resume(
        &job,
        json!({
            "task_ids": ["ORB-1"],
            "workspace_path": workspace,
            "base_branch": "agent-main",
            "inspection_revision": "abcdef0",
            "partition_index": 0,
        }),
        "job-short-inspection",
        audit.clone(),
        &host,
        None,
    )
    .expect_err("a 7-character inspection revision fails the pilot");

    let DispatchError::CliInvocationPermanent(message) = &error else {
        panic!("short inspection revision is permanent, got {error}");
    };
    assert!(
        message.contains("inspection_revision must be a full commit id"),
        "{message}"
    );
    assert!(
        error.is_non_retryable(),
        "ORB-14091: a short inspection revision must not be retried"
    );
    assert!(
        !calls.exists(),
        "the provider must not start for a rejected revision"
    );
    let events = audit.events_snapshot().expect("audit events");
    let starts = events
        .iter()
        .filter(|event| {
            matches!(
                &event.kind,
                V2AuditEventKind::ActivityStarted { activity_name, .. }
                    if activity_name == "pilot"
            )
        })
        .count();
    assert_eq!(starts, 1, "ORB-14091: one task-pilot attempt, got {starts}");
    assert!(
        events
            .iter()
            .all(|event| !matches!(event.kind, V2AuditEventKind::StepRetry { .. })),
        "a permanent inspection failure emits no step retry"
    );
}

#[test]
fn validation_failures_are_permanent() {
    if !super::run_isolated(concat!(
        module_path!(),
        "::validation_failures_are_permanent"
    )) {
        return;
    }
    let temp = tempdir().expect("tempdir");
    let repo = temp.path().join("repo");
    let revision = super::orchestrator_env::init_repo(&repo);
    let other = "0123456789abcdef0123456789abcdef01234567";
    assert_ne!(revision, other);
    let revision = revision.as_str();
    let cases = [
        (
            json!({"inspection_revision": ""}),
            Some(repo.as_path()),
            Some("reviewer"),
            "pinned inspection_revision",
        ),
        (
            json!({"inspection_revision": 7}),
            Some(repo.as_path()),
            Some("reviewer"),
            "must be a commit id",
        ),
        (
            json!({"inspection_revision": "abcdef0"}),
            Some(repo.as_path()),
            Some("reviewer"),
            "full commit id",
        ),
        (
            json!({"inspection_revision": "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz"}),
            Some(repo.as_path()),
            Some("reviewer"),
            "full commit id",
        ),
        (
            json!({"inspection_revision": other, "source_revision": revision}),
            None,
            Some("reviewer"),
            "differs from the prepared source_revision",
        ),
        (
            json!({"inspection_revision": revision}),
            Some(repo.as_path()),
            Some("implementer"),
            "reviewer filesystem profile",
        ),
        (
            json!({"inspection_revision": revision}),
            None,
            Some("reviewer"),
            "requires a workspace",
        ),
    ];
    for (input, source, profile, needle) in cases {
        assert_permanent(inspect_at_boundary(&input, source, profile), needle);
    }
}

/// Supply the same inspection inputs to the exported provider preparation boundary.
/// Every row refuses before the fixture provider can execute.
fn inspect_at_boundary(
    input: &serde_json::Value,
    source: Option<&std::path::Path>,
    profile: Option<&str>,
) -> Result<orbit_engine::DispatchOutcome, DispatchError> {
    let mut input = input.clone();
    if let Some(source) = source {
        input["workspace_path"] = json!(source);
    }
    let audit = std::sync::Arc::new(orbit_engine::V2AuditWriter::new(
        "inspection-validation",
        "codex:test",
        std::sync::Arc::new(orbit_agent::loop_engine::audit::NullSink),
    ));
    orbit_engine::activity_job::cli_runner::run_cli_backend(
        &TestHost::with_command("/bin/true".into()),
        &super::cli_support::test_agent_loop_spec_for("codex", std::time::Duration::from_secs(5)),
        "inspection-validation",
        "inspection-validation",
        audit,
        &input,
        profile,
    )
}

fn assert_permanent(result: Result<orbit_engine::DispatchOutcome, DispatchError>, needle: &str) {
    let error = result.expect_err("deterministic inspection failure");
    let DispatchError::CliInvocationPermanent(message) = &error else {
        panic!("ORB-14091: expected a permanent inspection failure, got {error}");
    };
    assert!(
        error.is_non_retryable(),
        "permanent inspection failures skip the retry wrapper: {error}"
    );
    assert!(message.contains(needle), "{message}");
}

#[test]
fn a_commit_lookup_killed_by_a_signal_stays_retryable() {
    if !super::run_isolated(concat!(
        module_path!(),
        "::a_commit_lookup_killed_by_a_signal_stays_retryable"
    )) {
        return;
    }
    if let Some(stub_dir) = std::env::var_os(STUB_GIT_DIR_ENV) {
        let temp = tempdir().expect("tempdir");
        let repo = temp.path().join("repo");
        let revision = super::orchestrator_env::init_repo(&repo);
        fs::write(Path::new(&stub_dir).join(KILL_VERIFY_MARKER), "").expect("kill switch");
        assert_retryable(
            inspect_at_boundary(
                &json!({"inspection_revision": revision, "source_revision": revision}),
                Some(&repo),
                Some("reviewer"),
            ),
            "rev-parse --verify",
        );
        return;
    }
    run_child_with_stub_git(KILLED_LOOKUP_CHILD);
}

/// [ORB-39045] Permission, IO, lock and signal failures during the ancestry
/// walk do not prove a parent object is missing. Through task-pilot job
/// dispatch they stay retryable, exhaust configured step retries, never read as
/// missing history, and never start the provider.
#[test]
fn transient_ancestry_failures_retry_at_task_pilot() {
    if !super::run_isolated(concat!(
        module_path!(),
        "::transient_ancestry_failures_retry_at_task_pilot"
    )) {
        return;
    }
    if let Some(stub_dir) = std::env::var_os(STUB_GIT_DIR_ENV) {
        let stub_dir = Path::new(&stub_dir);
        let temp = tempdir().expect("tempdir");
        let repo = temp.path().join("repo");
        let revision = super::orchestrator_env::init_repo(&repo);
        let calls = temp.path().join("provider-calls");
        let script = temp.path().join("claude");
        write_executable(
            &script,
            &format!(
                "#!/bin/sh\nprintf x >> '{}'\ncat > /dev/null\nprintf '%s\\n' '{{\"schemaVersion\":1,\"status\":\"success\",\"result\":{{}},\"error\":null}}'\n",
                calls.display()
            ),
        );
        let max_attempts = 2_u32;
        let job = retried_task_pilot_job(max_attempts);
        let host = TestHost::with_command(script.display().to_string());
        let log_stderr_path = stub_dir.join(LOG_STDERR_MARKER);
        let log_code_path = stub_dir.join(LOG_CODE_MARKER);
        let log_kill_path = stub_dir.join(LOG_KILL_MARKER);
        let log_calls_path = stub_dir.join(LOG_CALLS_MARKER);

        let cases = [
            (
                "permission-denied",
                Some(128),
                format!(
                    "error: unable to open loose object {MISSING_PARENT_OBJECT}: Permission denied\nerror: Could not read {MISSING_PARENT_OBJECT}\nfatal: Failed to traverse parents of commit {revision}\n"
                ),
            ),
            (
                "io-error",
                Some(128),
                format!(
                    "error: unable to read object {MISSING_PARENT_OBJECT}: Input/output error\nerror: Could not read {MISSING_PARENT_OBJECT}\nfatal: Failed to traverse parents of commit {revision}\n"
                ),
            ),
            (
                "lock",
                Some(128),
                format!(
                    "error: Could not read {MISSING_PARENT_OBJECT}\nfatal: Unable to create '{}/.git/index.lock': File exists.\n",
                    repo.display()
                ),
            ),
            (
                "signal",
                None,
                format!(
                    "error: Could not read {MISSING_PARENT_OBJECT}\nfatal: Failed to traverse parents of commit {revision}\n"
                ),
            ),
        ];

        let mut failures = Vec::new();
        for (case, exit_code, stderr) in cases {
            fs::write(&log_stderr_path, &stderr).expect("write log stderr");
            match exit_code {
                Some(code) => {
                    fs::write(&log_code_path, code.to_string()).expect("write log exit code");
                    let _ = fs::remove_file(&log_kill_path);
                }
                None => {
                    fs::write(&log_kill_path, "").expect("enable log kill");
                    let _ = fs::remove_file(&log_code_path);
                }
            }
            let _ = fs::remove_file(&log_calls_path);

            let job_id = format!("job-ancestry-{case}");
            let audit = persisted_writer(
                &temp.path().join(format!("audit-{case}")),
                &job_id,
                "claude:test",
            );
            let error = execute_job_with_resume(
                &job,
                json!({
                    "task_ids": ["ORB-1"],
                    "workspace_path": repo,
                    "base_branch": "agent-main",
                    "inspection_revision": revision,
                    "source_revision": revision,
                    "partition_index": 0,
                }),
                &job_id,
                audit.clone(),
                &host,
                None,
            )
            .expect_err("transient ancestry failure fails after exhausting retries");
            match &error {
                DispatchError::CliInvocationFailed(message) => {
                    if error.is_non_retryable() {
                        failures.push(format!(
                            "{case}: transient ancestry failure must stay retryable: {error}"
                        ));
                    }
                    if !message.contains("git log -s --pretty=format:") {
                        failures.push(format!("{case}: missing git log context: {message}"));
                    }
                    if message.contains("missing history") {
                        failures.push(format!(
                            "{case}: transient ancestry failure must not read as missing history: {message}"
                        ));
                    }
                }
                other => failures.push(format!(
                    "{case}: expected retryable CliInvocationFailed, got {other}"
                )),
            }
            let log_calls = fs::read_to_string(&log_calls_path)
                .unwrap_or_default()
                .len();
            if log_calls != max_attempts as usize {
                failures.push(format!(
                    "{case}: expected git log probe on every attempt ({max_attempts}), got {log_calls}"
                ));
            }
            if calls.exists() {
                failures.push(format!(
                    "{case}: provider must not launch when ancestry probe fails"
                ));
            }
            let events = audit.events_snapshot().expect("audit events");
            let starts = events
                .iter()
                .filter(|event| {
                    matches!(
                        &event.kind,
                        V2AuditEventKind::ActivityStarted { activity_name, .. }
                            if activity_name == "pilot"
                    )
                })
                .count();
            if starts != max_attempts as usize {
                failures.push(format!(
                    "{case}: expected {max_attempts} pilot attempts, got {starts}"
                ));
            }
            let retries = events
                .iter()
                .filter(|event| {
                    matches!(
                        &event.kind,
                        V2AuditEventKind::StepRetry { step_id, .. }
                            if step_id == "pilot"
                    )
                })
                .count();
            if retries != (max_attempts - 1) as usize {
                failures.push(format!(
                    "{case}: expected {} step retries, got {retries}",
                    max_attempts - 1
                ));
            }
            match events.iter().rev().find_map(|event| match &event.kind {
                V2AuditEventKind::StepFinished {
                    step_id,
                    error_message,
                    ..
                } if step_id == "pilot" => error_message.as_deref(),
                _ => None,
            }) {
                Some(finished) if finished.contains("missing history") => failures.push(format!(
                    "{case}: transient ancestry failure must not read as missing history: {finished}"
                )),
                Some(_) => {}
                None => failures.push(format!("{case}: missing pilot StepFinished error message")),
            }
        }
        assert!(
            failures.is_empty(),
            "transient ancestry failure(s):\n{}",
            failures.join("\n")
        );
        return;
    }
    run_child_with_stub_git(TRANSIENT_ANCESTRY_CHILD);
}

#[test]
fn slow_full_ancestry_copy_outlasts_the_local_deadline() {
    if !super::run_isolated(concat!(
        module_path!(),
        "::slow_full_ancestry_copy_outlasts_the_local_deadline"
    )) {
        return;
    }
    if let Some(stub_dir) = std::env::var_os(STUB_GIT_DIR_ENV) {
        fs::write(Path::new(&stub_dir).join("clocked-fetch"), "").expect("clocked copy");
        let temp = tempdir().expect("tempdir");
        let repo = temp.path().join("repo");
        let revision = super::orchestrator_env::init_repo(&repo);
        let provider = temp.path().join("grok");
        write_executable(
            &provider,
            r#"#!/bin/sh
cat > /dev/null
head=$(git rev-parse HEAD) || exit 1
printf '{"schemaVersion":1,"status":"success","result":{"head":"%s"},"error":null}\n' "$head"
"#,
        );
        let audit = std::sync::Arc::new(orbit_engine::V2AuditWriter::new(
            "slow-inspection",
            "grok:test",
            std::sync::Arc::new(orbit_agent::loop_engine::audit::NullSink),
        ));
        use orbit_common::test_env::{
            SupervisorSeam, with_supervision_clock, with_supervisor_seam,
        };
        use std::cell::Cell;
        use std::rc::Rc;
        use std::time::{Duration, Instant};
        let origin = Instant::now();
        let now = Rc::new(Cell::new(origin));
        let clock = Rc::clone(&now);
        let ready = Path::new(&stub_dir).join("fetch-ready");
        let release = Path::new(&stub_dir).join("fetch-release");
        orbit_common::test_env::create_fixture_fifo(&release).expect("copy release FIFO");
        let seam = SupervisorSeam {
            wait: Some(Box::new(move |child| {
                if ready.exists() {
                    fs::remove_file(&ready).expect("consume copy readiness");
                    now.set(origin + Duration::from_secs(11));
                    // The copy remains blocked for this deadline decision. A
                    // local (10s) budget fails before the next poll releases it.
                    return Ok(None);
                }
                if now.get() != origin && release.exists() {
                    orbit_common::test_env::release_fixture_fifo(
                        &release,
                        Instant::now() + orbit_common::test_env::FIXTURE_STEP_DEADLINE,
                    )
                    .expect("release copy under its bulk deadline");
                    fs::remove_file(&release).expect("consume copy FIFO");
                }
                child.try_wait()
            })),
            ..SupervisorSeam::default()
        };
        let outcome = with_supervision_clock(move || clock.get(), || with_supervisor_seam(seam, ||
        orbit_engine::activity_job::cli_runner::run_cli_backend(
            &TestHost::with_command(provider.display().to_string()),
            &super::cli_support::test_agent_loop_spec_for("grok", std::time::Duration::from_secs(5)),
            "slow-inspection", "slow-inspection", audit,
            &json!({"inspection_revision": revision, "source_revision": revision, "workspace_path": repo}),
            Some("reviewer"),
        ))).expect("a copy under the bulk bound seeds the slot");
        assert!(
            outcome.success,
            "the inspection checkout can be read: {:?}",
            outcome.output
        );
        assert_eq!(outcome.output["head"], revision);
        return;
    }
    run_child_with_stub_git(SLOW_COPY_CHILD);
}

#[test]
fn bounded_fetch_timeout_holds_pilot_step_without_retry_or_recovery() {
    if !super::run_isolated(concat!(
        module_path!(),
        "::bounded_fetch_timeout_holds_pilot_step_without_retry_or_recovery"
    )) {
        return;
    }
    if let Some(stub_dir) = std::env::var_os(STUB_GIT_DIR_ENV) {
        let stub_dir = Path::new(&stub_dir);
        set_fetch_delay(stub_dir, 10);
        let temp = tempdir().expect("tempdir");
        let repo = temp.path().join("repo");
        let revision = super::orchestrator_env::init_repo(&repo);
        let calls = temp.path().join("provider-calls");
        let provider = temp.path().join("grok");
        write_executable(
            &provider,
            &format!(
                "#!/bin/sh\nprintf x >> '{}'\ncat > /dev/null\nhead=$(git rev-parse HEAD) || exit 1\nprintf '{{\"schemaVersion\":1,\"status\":\"success\",\"result\":{{\"head\":\"%s\",\"cwd\":\"%s\"}},\"error\":null}}\\n' \"$head\" \"$(pwd)\"\n",
                calls.display()
            ),
        );
        let asset = load_activity_asset(include_str!(
            "../../../../orbit-core/assets/activities/task_pilot.yaml"
        ))
        .expect("task_pilot asset");
        let ActivityV2Spec::AgentLoop(mut spec) = asset.spec.spec.clone() else {
            panic!("task_pilot is an agent loop");
        };
        spec.provider = orbit_types::workflow::activity_job::Provider::Grok;
        spec.model = None;
        let pilot_target = TargetStep {
            spec: ActivityV2Spec::AgentLoop(spec),
            activity_name: Some("task_pilot".to_string()),
            input_schema_json: Some(asset.spec.input_schema_json.clone()),
            fs_profile: asset.spec.fs_profile.clone(),
            default_input: None,
            timeout_seconds: 0,
        };
        let fanout_job = JobV2 {
            schema_version: 2,
            state: JobScheduleState::Enabled,
            owns_task_worktree: false,
            checkout: None,
            task_delivery: None,
            default_input: None,
            recovery_activity: None,
            resolved_recovery_activity: None,
            failure_activity: None,
            resolved_failure_activity: None,
            final_recovery_activity: None,
            resolved_final_recovery_activity: None,
            steering_gate: None,
            max_active_runs: 1,
            kind: JobKind::Workflow,
            expire_when: None,
            steps: vec![JobV2Step {
                id: "pilots".to_string(),
                stage: None,
                when: None,
                retry: None,
                recovery_activity: None,
                resolved_recovery_activity: None,
                wait_until: None,
                expire_when: None,
                reuse_when: None,
                require_result: None,
                body: JobV2StepBody::FanOut {
                    fan_out: orbit_types::workflow::activity_job::FanOutBlock {
                        items: "{{ input.partitions }}".to_string(),
                        max_workers: 1,
                        worker: Box::new(JobV2Step {
                            id: "pilot".to_string(),
                            stage: None,
                            when: None,
                            retry: Some(RetrySpec {
                                max_attempts: 3,
                                initial_backoff_ms: 1,
                                backoff_cap_ms: 1,
                                backoff_strategy: BackoffStrategy::Linear,
                            }),
                            recovery_activity: None,
                            resolved_recovery_activity: None,
                            wait_until: None,
                            expire_when: None,
                            reuse_when: None,
                            require_result: None,
                            body: JobV2StepBody::Target(pilot_target),
                        }),
                    },
                    fan_in: orbit_types::workflow::activity_job::FanInSpec {
                        collect: Some("pilot_results".to_string()),
                        errors: None,
                        join: orbit_types::workflow::activity_job::JoinMode::Any,
                    },
                },
            }],
        };

        use std::time::Duration;

        let audit = persisted_writer(
            &temp.path().join("audit-held"),
            "job-fetch-timeout",
            "grok:test",
        );
        let host = TestHost::with_command(provider.display().to_string());
        let input = json!({
            "partitions": [{"partition_index": 0, "task_ids": ["ORB-1"]}],
            "task_ids": ["ORB-1"],
            "workspace_path": repo,
            "base_branch": "agent-main",
            "inspection_revision": revision,
            "source_revision": revision,
            "partition_index": 0,
        });
        let error = orbit_engine::test_support::with_source_inspection_fetch_deadline(
            Duration::from_millis(200),
            || {
                execute_job_with_resume(
                    &fanout_job,
                    input.clone(),
                    "job-fetch-timeout",
                    audit.clone(),
                    &host,
                    None,
                )
            },
        )
        .expect_err("a bounded fetch timeout must hold the pilot job");
        assert!(
            matches!(
                &error,
                DispatchError::SourceInspectionFetchTimeout(message)
                    if message.contains("process timed out") && message.contains("fetch")
            ),
            "expected SourceInspectionFetchTimeout, got {error:?}"
        );
        assert!(error.is_non_retryable());
        assert!(!error.allows_recovery());
        assert!(!calls.exists(), "provider must not launch on fetch timeout");
        let events = audit.events_snapshot().expect("audit events");
        assert!(
            events
                .iter()
                .all(|event| !matches!(event.kind, V2AuditEventKind::StepRetry { .. })),
            "fetch timeout must not burn step retries: {events:?}"
        );
        assert!(
            events.iter().any(|event| matches!(
                &event.kind,
                V2AuditEventKind::WorkerState { step_id, state, .. }
                    if step_id == "pilot" && state == "held"
            )),
            "expected held worker state in {events:?}"
        );
        assert!(
            events.iter().any(|event| matches!(
                &event.kind,
                V2AuditEventKind::StepFinished { step_id, outcome, .. }
                    if step_id == "pilot" && outcome == "held"
            )),
            "expected held step finish in {events:?}"
        );
        assert!(
            events.iter().any(|event| matches!(
                &event.kind,
                V2AuditEventKind::ActivityFinished { activity_name, outcome }
                    if activity_name == "pilot" && outcome == "held"
            )),
            "expected held activity finish in {events:?}"
        );

        // Once the stall clears, the same job reuses the slot and creates the
        // isolated pinned checkout.
        set_fetch_delay(stub_dir, 0);
        let ok_audit = persisted_writer(
            &temp.path().join("audit-ok"),
            "job-fetch-recovered",
            "grok:test",
        );
        let outcome = execute_job_with_resume(
            &fanout_job,
            input,
            "job-fetch-recovered",
            ok_audit,
            &host,
            None,
        )
        .expect("a healthy bounded fetch succeeds after a timeout hold");
        assert!(outcome.success, "{outcome:?}");
        let result = &outcome.pipeline["pilots"][0];
        assert_eq!(result["head"], revision);
        assert_ne!(
            Path::new(result["cwd"].as_str().expect("provider cwd")),
            repo.as_path(),
            "inspection must keep checkout isolation"
        );
        return;
    }
    run_child_with_stub_git(FETCH_TIMEOUT_HOLD_CHILD);
}

fn run_child_with_stub_git(test: &str) {
    let stub_dir = tempdir().expect("stub dir");
    set_fetch_delay(stub_dir.path(), 0);
    let delay = quote_posix_arg(&stub_dir.path().join("fetch-delay").display().to_string());
    let kill = quote_posix_arg(
        &stub_dir
            .path()
            .join(KILL_VERIFY_MARKER)
            .display()
            .to_string(),
    );
    let clocked = quote_posix_arg(&stub_dir.path().join("clocked-fetch").display().to_string());
    let ready = quote_posix_arg(&stub_dir.path().join("fetch-ready").display().to_string());
    let release = quote_posix_arg(&stub_dir.path().join("fetch-release").display().to_string());
    let log_stderr = quote_posix_arg(
        &stub_dir
            .path()
            .join(LOG_STDERR_MARKER)
            .display()
            .to_string(),
    );
    let log_code = quote_posix_arg(&stub_dir.path().join(LOG_CODE_MARKER).display().to_string());
    let log_kill = quote_posix_arg(&stub_dir.path().join(LOG_KILL_MARKER).display().to_string());
    let log_calls = quote_posix_arg(&stub_dir.path().join(LOG_CALLS_MARKER).display().to_string());
    let git_path = quote_posix_arg(&real_git_path().display().to_string());
    write_executable(
        &stub_dir.path().join("git"),
        &format!(
            "#!/bin/sh\ncase \" $* \" in\n  *\" fetch \"*) if [ -e {clocked} ]; then : > {ready}; read go < {release}; else sleep \"$(cat {delay})\"; fi ;;\n  *\" --verify \"*) [ -e {kill} ] && kill -9 $$ ;;\n  *\" log -s --pretty=format: \"*) if [ -e {log_stderr} ]; then printf x >> {log_calls}; cat {log_stderr} >&2; [ -e {log_kill} ] && kill -9 $$; exit \"$(cat {log_code})\"; fi ;;\nesac\nexec {git_path} \"$@\"\n"
        ),
    );
    let mut paths = vec![stub_dir.path().to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));

    let output_dir = tempdir().expect("child output dir");
    let mut command = Command::new(std::env::current_exe().expect("test binary"));
    command
        .args(["--exact", test, "--nocapture"])
        .env(STUB_GIT_DIR_ENV, stub_dir.path())
        .env("PATH", std::env::join_paths(paths).expect("stub PATH"));
    let output = run_child_test(&mut command, test, output_dir.path());
    assert_child_test_passed(test, output.status, &output.stdout, &output.stderr);
}

fn set_fetch_delay(stub_dir: &Path, seconds: u64) {
    fs::write(stub_dir.join("fetch-delay"), seconds.to_string()).expect("fetch delay");
}

fn real_git_path() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git on PATH")
}

fn assert_retryable(result: Result<orbit_engine::DispatchOutcome, DispatchError>, needle: &str) {
    let error = result.expect_err("retryable inspection failure");
    let DispatchError::CliInvocationFailed(message) = &error else {
        panic!("ORB-14091: expected a retryable inspection failure, got {error}");
    };
    assert!(
        !error.is_non_retryable(),
        "slot exhaustion and git/IO stay retryable: {error}"
    );
    assert!(message.contains(needle), "{message}");
}

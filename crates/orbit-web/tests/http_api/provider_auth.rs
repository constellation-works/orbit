//! Drain readiness shows every provider reading's age and the authentication
//! failures that no success of that provider account on that host has cleared.
//! A success clears a failure only for the same account, and only when it
//! started after the failure. An observed run clears only through its matching
//! successful observation, not through the owner's crew account.

use chrono::{Duration, Utc};
use orbit_types::task::ExecutionLocation;
use orbit_types::telemetry::{ProviderLimitObservation, ProviderLimitSource};
use orbit_types::workflow::{ActivityCrewDraw, JobRunStep, JobTargetType, PipelineState};
use orbit_types::workflow::{JobRun, JobRunState};
use serde_json::{Value, json};

use super::support::{Fixture, isolated, json_ok};

const WS: &str = "ws_http_fixture";

struct ObservationFixture<'a> {
    event_id: &'a str,
    run_id: &'a str,
    host_id: &'a str,
    host_name: Option<&'a str>,
    provider: &'a str,
    crew: Option<&'a str>,
    account: Option<&'a str>,
    started_at: chrono::DateTime<Utc>,
    finished_at: chrono::DateTime<Utc>,
    success: bool,
    failure_class: Option<orbit_types::workflow::ProviderFailureClass>,
}

/// A successful enclosing run plus the trusted observation that names the
/// account it actually used.
struct ObservedSuccess<'a> {
    run_id: &'a str,
    event_id: &'a str,
    host: &'a str,
    crew: &'a str,
    account: Option<&'a str>,
    started_at: chrono::DateTime<Utc>,
    success: bool,
}

#[test]
fn readiness_shows_stale_readings_and_clears_a_host_auth_failure_after_success() {
    isolated(
        "provider_auth::readiness_shows_stale_readings_and_clears_a_host_auth_failure_after_success",
        || {
            let fixture = claude_fixture();
            let now = Utc::now();
            orbit_core::runtime::record_provider_limit(
                fixture.runtime.stored(),
                &reading(
                    "codex",
                    "seven_day",
                    92.0,
                    now - Duration::days(3),
                    now + Duration::days(4),
                ),
            )
            .unwrap();
            orbit_core::runtime::record_provider_limit(
                fixture.runtime.stored(),
                &reading("claude", "five_hour", 40.0, now, now + Duration::hours(5)),
            )
            .unwrap();

            let auth_early = now - Duration::minutes(10);
            let auth_late = now - Duration::minutes(9);
            let capacity_at = now - Duration::minutes(8);
            let other_host_at = now - Duration::minutes(7);
            save_failed(
                &fixture,
                "jrun-auth-early",
                "dk-server-2",
                auth_early,
                "provider_unavailable",
                "[provider_unavailable] provider=claude token expired",
            );
            save_failed(
                &fixture,
                "jrun-auth-late",
                "dk-server-2",
                auth_late,
                "provider_unavailable",
                "[provider_unavailable] provider=claude token expired",
            );
            save_failed(
                &fixture,
                "jrun-capacity",
                "dk-server-2",
                capacity_at,
                "provider_capacity",
                "[provider_capacity] provider=claude overloaded",
            );
            save_failed(
                &fixture,
                "jrun-auth-other-host",
                "dk-server-1",
                other_host_at,
                "provider_unavailable",
                "[provider_unavailable] provider=claude token expired",
            );

            let server = fixture.server(false);
            let uri = format!("/api/workflows/auto/readiness?workspace={WS}");
            let before = json_ok(server.get(&uri));
            assert_reading(&before["provider_limits"], "codex", true, 2 * 24 * 3600);
            assert_reading(&before["provider_limits"], "claude", false, 0);
            let auth = auth_item(&before["provider_auth_failures"], "dk-server-2", "claude");
            let runs = run_ids(auth);
            assert_eq!(
                runs,
                vec!["jrun-auth-early".to_string(), "jrun-auth-late".to_string()],
                "the standing failure names both runs, oldest first, and not the capacity run: {auth}"
            );
            let fix = auth["fix_command"].as_str().unwrap_or_default();
            assert!(
                fix.contains("claude auth login"),
                "the fix command tells the operator how to renew the login: {fix}"
            );
            assert!(
                auth_item(&before["provider_auth_failures"], "dk-server-1", "claude")["runs"]
                    .as_array()
                    .is_some_and(|runs| {
                        runs.iter()
                            .any(|run| run["run_id"] == "jrun-auth-other-host")
                    }),
                "another host's failure stays visible: {}",
                before["provider_auth_failures"]
            );

            save_success(
                &fixture,
                "jrun-auth-cleared",
                "dk-server-2",
                now - Duration::seconds(30),
                now - Duration::seconds(30),
            );
            let after = json_ok(server.get(&uri));
            assert!(
                !after["provider_auth_failures"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["host"] == "dk-server-2" && item["provider"] == "claude"),
                "a later successful claude run on that host clears it: {}",
                after["provider_auth_failures"]
            );
            assert!(
                auth_item(&after["provider_auth_failures"], "dk-server-1", "claude")["runs"]
                    .as_array()
                    .is_some_and(|runs| {
                        runs.iter()
                            .any(|run| run["run_id"] == "jrun-auth-other-host")
                    }),
                "the other host's failure is not cleared by this host's success: {}",
                after["provider_auth_failures"]
            );
            assert_reading(&after["provider_limits"], "claude", false, 0);
        },
    );
}

/// This host's failure names a credential its workspace file drops; another
/// host's failure is not explained by this host's config.
#[test]
fn a_local_auth_failure_names_the_credential_the_workspace_file_drops() {
    isolated(
        "provider_auth::a_local_auth_failure_names_the_credential_the_workspace_file_drops",
        || {
            let fixture = claude_fixture();
            let global_path = fixture.global.join("config.toml");
            let mut global = std::fs::read_to_string(&global_path).unwrap();
            global.push_str("\n[execution.env]\npass = [\"CLAUDE_CODE_OAUTH_TOKEN\"]\n");
            std::fs::write(global_path, global).unwrap();
            let fixture = fixture.with_workspace_config("\n# a workspace config layer\n");

            let at = Utc::now() - Duration::minutes(10);
            let message = "[provider_unavailable] provider=claude token expired";
            save_failed(
                &fixture,
                "jrun-there",
                "dk-server-1",
                at,
                "provider_unavailable",
                message,
            );
            // A run that recorded no machine ran on this one.
            let mut here = located("here", at, JobRunState::Failed, Some("opus"));
            here.run_id = "jrun-here".into();
            here.executed_on = None;
            fixture.save_run(&here);
            put_failed_step(&fixture, "jrun-here", at, "provider_unavailable", message);

            let server = fixture.server(false);
            let readiness =
                json_ok(server.get(&format!("/api/workflows/auto/readiness?workspace={WS}")));
            let fixes: Vec<(String, String)> = readiness["provider_auth_failures"]
                .as_array()
                .unwrap()
                .iter()
                .map(|item| {
                    (
                        run_ids(item).join(","),
                        item["fix_command"].as_str().unwrap().to_string(),
                    )
                })
                .collect();
            assert_eq!(fixes.len(), 2, "{fixes:?}");
            for (runs, fix) in fixes {
                assert_eq!(
                    fix.contains("CLAUDE_CODE_OAUTH_TOKEN in `execution.env.pass`"),
                    runs == "jrun-here",
                    "{runs}: {fix}"
                );
            }
        },
    );
}

#[test]
fn fleet_drains_names_the_machine_for_each_auth_failure() {
    isolated(
        "provider_auth::fleet_drains_names_the_machine_for_each_auth_failure",
        || {
            let fixture = claude_fixture();
            let now = Utc::now();
            save_failed(
                &fixture,
                "jrun-fleet-auth-1",
                "dk-server-1",
                now - Duration::minutes(10),
                "provider_unavailable",
                "[provider_unavailable] provider=claude token expired",
            );
            save_failed(
                &fixture,
                "jrun-fleet-auth-2",
                "dk-server-2",
                now - Duration::minutes(9),
                "provider_unavailable",
                "[provider_unavailable] provider=claude token expired",
            );
            orbit_core::runtime::record_provider_limit(
                fixture.runtime.stored(),
                &ProviderLimitObservation {
                    provider: "codex".into(),
                    account: None,
                    model: None,
                    window: Some("five_hour".into()),
                    exhausted: true,
                    source: ProviderLimitSource::Event,
                    resets_at: Some(now + Duration::hours(2)),
                    used_percent: Some(100.0),
                    window_minutes: Some(300),
                    gating: true,
                    partial: false,
                    observed_at: now,
                    run_id: None,
                    crew: None,
                    detail: String::new(),
                },
            )
            .unwrap();

            let server = fixture.server(false);
            let payload = json_ok(server.get("/api/fleet/drains"));
            let row = payload["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["workspace_id"] == WS)
                .unwrap_or_else(|| panic!("fleet row for {WS} in {payload}"));
            let holds: Vec<&str> = row["holds"]
                .as_array()
                .unwrap()
                .iter()
                .map(|value| value.as_str().unwrap())
                .collect();
            assert!(
                holds.contains(&"claude authentication failed on dk-server-1"),
                "first machine's login hold names its machine: {holds:?}"
            );
            assert!(
                holds.contains(&"claude authentication failed on dk-server-2"),
                "second machine's login hold names its machine: {holds:?}"
            );
            assert_eq!(
                holds
                    .iter()
                    .filter(|hold| hold.contains("authentication failed"))
                    .count(),
                2,
                "one authentication hold per machine: {holds:?}"
            );
            let mut seen = std::collections::HashSet::new();
            assert!(
                holds.iter().all(|hold| seen.insert(*hold)),
                "no two identical hold labels: {holds:?}"
            );
            assert!(
                holds.contains(&"codex usage limit"),
                "usage-limit holds are unchanged: {holds:?}"
            );
        },
    );
}

#[test]
fn host_resources_carry_the_hosts_provider_readings_for_the_top_bar() {
    isolated(
        "provider_auth::host_resources_carry_the_hosts_provider_readings_for_the_top_bar",
        || {
            let fixture = claude_fixture();
            let server = fixture.server(false);
            let empty = json_ok(server.get("/api/host/resources"));
            assert_eq!(
                empty["provider_limits"],
                serde_json::json!([]),
                "a host with no readings answers an empty list, not a missing field"
            );

            let now = Utc::now();
            orbit_core::runtime::record_provider_limit(
                fixture.runtime.stored(),
                &reading(
                    "codex",
                    "seven_day",
                    92.0,
                    now - Duration::days(3),
                    now + Duration::days(4),
                ),
            )
            .unwrap();
            orbit_core::runtime::record_provider_limit(
                fixture.runtime.stored(),
                &reading("claude", "five_hour", 40.0, now, now + Duration::hours(5)),
            )
            .unwrap();
            // The workspace query is ignored: the bar names the host, not a workspace.
            let sample = json_ok(server.get("/api/host/resources?workspace=missing"));
            assert!(
                sample["cpu"].is_object(),
                "the resource sample is still served: {sample}"
            );
            assert_reading(&sample["provider_limits"], "codex", true, 2 * 24 * 3600);
            assert_reading(&sample["provider_limits"], "claude", false, 0);
            let claude = sample["provider_limits"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["provider"] == "claude"))
                .unwrap();
            assert_eq!(claude["window"], "five_hour");
            assert_eq!(claude["used_percent"], 40.0);
            assert_eq!(claude["gated"], false);
            let pressures = sample["provider_pressures"].as_array().unwrap();
            let claude_pressure = pressures
                .iter()
                .find(|item| item["provider"] == "claude")
                .unwrap();
            assert_eq!(
                claude_pressure["pressure"], 1.0,
                "five-hour windows are neutral"
            );
            assert!(claude_pressure["pressure_window"].is_null());
            let codex_pressure = pressures
                .iter()
                .find(|item| item["provider"] == "codex")
                .unwrap();
            // The codex reading is 3 days old and below exhaustion, so it
            // stopped steering weekly pressure 6 hours after it was taken.
            assert_eq!(
                codex_pressure["pressure"], 1.0,
                "a stale reading below exhaustion is neutral"
            );
            assert!(codex_pressure["pressure_window"].is_null());
            assert!(sample["crew_pressures"].is_array());
            assert!(claude["threshold"].is_number() || claude["threshold"] == "off");
        },
    );
}

#[test]
fn readiness_keeps_a_failure_that_an_overlapping_success_did_not_clear() {
    isolated(
        "provider_auth::readiness_keeps_a_failure_that_an_overlapping_success_did_not_clear",
        || {
            let fixture = claude_fixture();
            let now = Utc::now();
            save_failed(
                &fixture,
                "jrun-auth",
                "dk-server-2",
                now - Duration::minutes(10),
                "provider_unavailable",
                "[provider_unavailable] provider=claude token expired",
            );
            // Started before the failure and finished after it: the run was
            // already using the credentials that then failed, so it does not
            // show that the login works now.
            save_success(
                &fixture,
                "jrun-overlap",
                "dk-server-2",
                now - Duration::minutes(15),
                now - Duration::minutes(5),
            );

            let server = fixture.server(false);
            let uri = format!("/api/workflows/auto/readiness?workspace={WS}");
            let overlapped = json_ok(server.get(&uri));
            let auth = auth_item(
                &overlapped["provider_auth_failures"],
                "dk-server-2",
                "claude",
            );
            assert_eq!(
                run_ids(auth),
                vec!["jrun-auth".to_string()],
                "a success that started before the failure leaves it standing: {auth}"
            );

            save_success(
                &fixture,
                "jrun-after",
                "dk-server-2",
                now - Duration::minutes(2),
                now - Duration::minutes(1),
            );
            let cleared = json_ok(server.get(&uri));
            assert!(
                !cleared["provider_auth_failures"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| item["host"] == "dk-server-2" && item["provider"] == "claude"),
                "a success that started after the failure clears it: {}",
                cleared["provider_auth_failures"]
            );
        },
    );
}

#[test]
fn readiness_counts_recorded_draws_instead_of_the_task_crew() {
    isolated(
        "provider_auth::readiness_counts_recorded_draws_instead_of_the_task_crew",
        || {
            let fixture = claude_fixture();
            let now = Utc::now();
            save_failed(
                &fixture,
                "jrun-auth",
                "dk-server-2",
                now - Duration::minutes(10),
                "provider_unavailable",
                "[provider_unavailable] provider=claude token expired",
            );
            let server = fixture.server(false);
            let uri = format!("/api/workflows/auto/readiness?workspace={WS}");
            for (job, key) in [
                ("task_pilot_pipeline", "workflow.low_complexity_crews"),
                (
                    "blocked_task_recovery_pipeline",
                    "workflow.final_recovery_crews",
                ),
                ("finding_verification_pipeline", ""),
            ] {
                for drawn in [Some("codex_fixture"), None, Some("opus")] {
                    let mut run = located(
                        "dk-server-2",
                        now - Duration::minutes(2),
                        JobRunState::Success,
                        Some("opus"),
                    );
                    run.run_id = format!("jrun-{job}");
                    run.job_id = job.into();
                    let mut state = PipelineState::new(run.run_id.clone(), job.into(), json!({}));
                    if let Some(crew) = drawn {
                        if key.is_empty() {
                            state.pipeline = json!({
                                "prepare": {"partitions": [{"crew": crew}]},
                                "verdict_results": [{"tasks": []}],
                            });
                        } else {
                            state.activity_crew_draws.insert(
                                key.into(),
                                ActivityCrewDraw {
                                    crew: crew.into(),
                                    source: key.into(),
                                    eligible_pool: Vec::new(),
                                    auto_effort: None,
                                },
                            );
                        }
                    }
                    fixture
                        .runtime
                        .stored()
                        .sqlite_store()
                        .unwrap()
                        .write(|tx| {
                            tx.job_run().put(
                                &fixture.runtime.base().workspace_id().unwrap(),
                                &run,
                                Some(&state),
                            )
                        })
                        .unwrap();
                    let readiness = json_ok(server.get(&uri));
                    let standing = readiness["provider_auth_failures"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|item| item["host"] == "dk-server-2" && item["provider"] == "claude");
                    assert_eq!(
                        standing,
                        drawn != Some("opus"),
                        "{job} with draw {drawn:?} must clear only the drawn provider: {readiness}"
                    );
                    // Remove this success from the next case's seven-day projection.
                    let expired = now - Duration::days(8);
                    run.created_at = expired;
                    run.started_at = Some(expired);
                    run.finished_at = Some(expired);
                    fixture.save_run(&run);
                }
            }
        },
    );
}

/// A fixture whose `opus` crew runs on claude, so runs that resolve to it
/// count as claude runs.
fn claude_fixture() -> Fixture {
    let fixture = Fixture::new();
    let global_path = fixture.global.join("config.toml");
    let mut global = std::fs::read_to_string(&global_path).unwrap();
    global.push_str(concat!(
        "\n[workflow]\ndefault_crew = \"opus\"\n",
        "\n[crews.opus]\nprovider = \"claude\"\nmodel = \"opus\"\n",
    ));
    global.push_str("\n[crews.codex_fixture]\nprovider = \"codex\"\nmodel = \"fixture\"\n");
    std::fs::write(global_path, global).unwrap();
    fixture
}

fn reading(
    provider: &str,
    window: &str,
    used_percent: f64,
    observed_at: chrono::DateTime<Utc>,
    resets_at: chrono::DateTime<Utc>,
) -> ProviderLimitObservation {
    ProviderLimitObservation {
        provider: provider.into(),
        account: None,
        model: None,
        window: Some(window.into()),
        exhausted: false,
        source: ProviderLimitSource::Event,
        resets_at: Some(resets_at),
        used_percent: Some(used_percent),
        window_minutes: Some(if window == "seven_day" || window == "secondary" {
            10080
        } else {
            300
        }),
        gating: true,
        partial: false,
        observed_at,
        run_id: None,
        crew: None,
        detail: String::new(),
    }
}

fn located(
    host: &str,
    at: chrono::DateTime<Utc>,
    state: JobRunState,
    crew: Option<&str>,
) -> JobRun {
    JobRun {
        build: None,
        run_id: String::new(),
        job_id: "fixture-provider".into(),
        attempt: 1,
        state,
        scheduled_at: at,
        created_at: at,
        started_at: Some(at),
        finished_at: Some(at),
        duration_ms: None,
        pid: None,
        pid_start_time: None,
        input: None,
        retry_source_run_id: None,
        knowledge_metrics: None,
        resolved_crew: crew.map(str::to_string),
        crew_model: None,
        steps: Vec::new(),
        executed_on: Some(ExecutionLocation {
            machine_id: format!("mid-{host}"),
            machine_name: Some(host.into()),
        }),
    }
}

fn save_failed(
    fixture: &Fixture,
    run_id: &str,
    host: &str,
    at: chrono::DateTime<Utc>,
    error_code: &str,
    error_message: &str,
) {
    let mut run = located(host, at, JobRunState::Failed, Some("opus"));
    run.run_id = run_id.into();
    fixture.save_run(&run);
    put_failed_step(fixture, run_id, at, error_code, error_message);
}

fn put_failed_step(
    fixture: &Fixture,
    run_id: &str,
    at: chrono::DateTime<Utc>,
    error_code: &str,
    error_message: &str,
) {
    let step = JobRunStep {
        held_cause: None,
        lock_wait_ms: None,
        step_index: 0,
        target_type: JobTargetType::Activity,
        target_id: "fixture".into(),
        started_at: Some(at),
        finished_at: Some(at),
        duration_ms: None,
        exit_code: Some(1),
        agent_response_json: None,
        state: JobRunState::Failed,
        error_code: Some(error_code.into()),
        failure_code: None,
        error_message: Some(error_message.into()),
    };
    fixture
        .runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run().put_step(
                &fixture.runtime.base().workspace_id().unwrap(),
                run_id,
                &step,
            )
        })
        .unwrap();
}

fn save_success(
    fixture: &Fixture,
    run_id: &str,
    host: &str,
    started: chrono::DateTime<Utc>,
    finished: chrono::DateTime<Utc>,
) {
    let mut run = located(host, started, JobRunState::Success, Some("opus"));
    run.finished_at = Some(finished);
    run.run_id = run_id.into();
    fixture.save_run(&run);
}

/// Store a trusted observation, then put the same row back as
/// `JobRunState::Success`. The observation helper records a running row, and
/// owner-account clearing is inferred only from a successful run.
fn save_observed_success(fixture: &Fixture, obs: ObservedSuccess<'_>) {
    let finished = obs.started_at + Duration::minutes(1);
    let host_id = format!("mid-{}", obs.host);
    save_invocation_observation(
        fixture,
        ObservationFixture {
            event_id: obs.event_id,
            run_id: obs.run_id,
            host_id: &host_id,
            host_name: Some(obs.host),
            provider: "codex",
            crew: Some(obs.crew),
            account: obs.account,
            started_at: obs.started_at,
            finished_at: finished,
            success: obs.success,
            failure_class: (!obs.success)
                .then_some(orbit_types::workflow::ProviderFailureClass::Capacity),
        },
    );
    let mut run = located(
        obs.host,
        obs.started_at,
        JobRunState::Success,
        Some(obs.crew),
    );
    run.run_id = obs.run_id.into();
    run.finished_at = Some(finished);
    fixture.save_run(&run);
}

fn assert_reading(readings: &Value, provider: &str, stale: bool, min_age_seconds: i64) {
    let reading = readings
        .as_array()
        .and_then(|items| items.iter().find(|item| item["provider"] == provider))
        .unwrap_or_else(|| panic!("missing {provider} reading in {readings}"));
    assert_eq!(
        reading["stale"], stale,
        "{provider} stale marker: {reading}"
    );
    let age = reading["age_seconds"].as_i64().unwrap_or(-1);
    if stale {
        assert!(
            age >= min_age_seconds,
            "{provider} age {age}s is not at least {min_age_seconds}s: {reading}"
        );
    } else {
        assert!(
            (0..120).contains(&age),
            "a fresh {provider} reading reports a small age, got {age}s: {reading}"
        );
    }
}

fn is_default_login(item: &Value) -> bool {
    item.get("account").is_none_or(Value::is_null)
}

fn auth_default_item<'a>(items: &'a Value, host: &str, provider: &str) -> &'a Value {
    items
        .as_array()
        .and_then(|rows| {
            rows.iter().find(|item| {
                item["host"] == host && item["provider"] == provider && is_default_login(item)
            })
        })
        .unwrap_or_else(|| {
            panic!("missing default-login auth failure for {provider} on {host} in {items}")
        })
}

fn auth_item<'a>(items: &'a Value, host: &str, provider: &str) -> &'a Value {
    items
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|item| item["host"] == host && item["provider"] == provider)
        })
        .unwrap_or_else(|| panic!("missing auth failure for {provider} on {host} in {items}"))
}

fn auth_account_item<'a>(items: &'a Value, host: &str, provider: &str, account: &str) -> &'a Value {
    items
        .as_array()
        .and_then(|rows| {
            rows.iter().find(|item| {
                item["host"] == host && item["provider"] == provider && item["account"] == account
            })
        })
        .unwrap_or_else(|| {
            panic!("missing auth failure for {provider}/{account} on {host} in {items}")
        })
}

fn run_ids(item: &Value) -> Vec<String> {
    item["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|run| run["run_id"].as_str().unwrap().to_string())
        .collect()
}

fn codex_account_fixture() -> Fixture {
    let fixture = Fixture::new();
    let global_path = fixture.global.join("config.toml");
    let mut global = std::fs::read_to_string(&global_path).unwrap();
    global.push_str(concat!(
        "\n[workflow]\ndefault_crew = \"opus\"\n",
        "\n[crews.opus]\nprovider = \"claude\"\nmodel = \"opus\"\n",
        "\n[crews.sol]\nprovider = \"codex\"\nmodel = \"sol\"\n",
        "\n[crews.sol_file]\nprovider = \"codex\"\nmodel = \"sol\"\n",
        "env = [\"CODEX_API_KEY=file:/Users/alice/.secrets/codex.json\"]\n",
    ));
    std::fs::write(global_path, global).unwrap();
    fixture
}

fn save_invocation_observation(fixture: &Fixture, obs: ObservationFixture<'_>) {
    let mut run = located(obs.host_id, obs.started_at, JobRunState::Running, obs.crew);
    run.run_id = obs.run_id.into();
    run.finished_at = Some(obs.finished_at);
    run.executed_on = Some(ExecutionLocation {
        machine_id: obs.host_id.into(),
        machine_name: obs.host_name.map(str::to_string),
    });
    fixture.save_run(&run);
    let event = orbit_types::workflow::V2AuditEvent {
        envelope: orbit_types::workflow::V2AuditEnvelope {
            schema_version: 2,
            event_type: "provider.invocation.observed".into(),
            event_id: obs.event_id.into(),
            ts: obs.finished_at,
            run_id: obs.run_id.into(),
            agent_identity: "fixture".into(),
            parent_event_id: None,
            workspace_path: None,
        },
        kind: orbit_types::workflow::V2AuditEventKind::ProviderInvocationObserved {
            provider: obs.provider.into(),
            crew: obs.crew.map(str::to_string),
            account: obs.account.map(str::to_string),
            started_at: obs.started_at,
            finished_at: obs.finished_at,
            success: obs.success,
            failure_class: obs.failure_class,
        },
    };
    fixture
        .runtime
        .stored()
        .insert_v2_audit_event(&orbit_core::test_support::V2AuditEventInsertParams {
            workspace_id: WS.into(),
            event_id: obs.event_id.into(),
            source: "v2_envelope".into(),
            schema_version: 2,
            event_type: "provider.invocation.observed".into(),
            ts: obs.finished_at,
            run_id: obs.run_id.into(),
            agent_identity: "fixture".into(),
            parent_event_id: None,
            workspace_path: None,
            payload_json: serde_json::to_string(&event).unwrap(),
        })
        .unwrap();
}

#[test]
fn readiness_clears_recovered_account_across_a_busy_observation_window() {
    isolated(
        "provider_auth::readiness_clears_recovered_account_across_a_busy_observation_window",
        || {
            let fixture = codex_account_fixture();
            let now = Utc::now();
            let fail_at = now - Duration::hours(6);
            // Older failure outside the 7-day window must never appear.
            save_failed(
                &fixture,
                "jrun-sol-too-old",
                "dk-server-2",
                now - Duration::days(8),
                "provider_unavailable",
                "[provider_unavailable] provider=codex account=sol token expired",
            );
            // Standing failure whose crew has no `env` on the owner host.
            save_failed(
                &fixture,
                "jrun-sol-fail",
                "dk-server-2",
                fail_at,
                "provider_unavailable",
                "[provider_unavailable] provider=codex account=sol token expired",
            );
            // Failure whose crew has a `file:` env mapping: hint lists only the
            // variable name, never the local path or empty parens.
            save_failed(
                &fixture,
                "jrun-sol-file-fail",
                "dk-server-2",
                fail_at,
                "provider_unavailable",
                "[provider_unavailable] provider=codex account=sol_file token expired",
            );
            // Unrelated and overlapping successes must not clear codex/sol.
            save_invocation_observation(
                &fixture,
                ObservationFixture {
                    event_id: "evt-default",
                    run_id: "jrun-codex-default-ok",
                    host_id: "mid-dk-server-2",
                    host_name: Some("dk-server-2"),
                    provider: "codex",
                    crew: Some("sol"),
                    account: None,
                    started_at: fail_at + Duration::minutes(5),
                    finished_at: fail_at + Duration::minutes(6),
                    success: true,
                    failure_class: None,
                },
            );
            save_invocation_observation(
                &fixture,
                ObservationFixture {
                    event_id: "evt-other-host",
                    run_id: "jrun-sol-other-host-ok",
                    host_id: "mid-dk-server-1",
                    host_name: Some("dk-server-1"),
                    provider: "codex",
                    crew: Some("sol"),
                    account: Some("sol"),
                    started_at: fail_at + Duration::minutes(5),
                    finished_at: fail_at + Duration::minutes(6),
                    success: true,
                    failure_class: None,
                },
            );
            save_invocation_observation(
                &fixture,
                ObservationFixture {
                    event_id: "evt-other-provider",
                    run_id: "jrun-claude-sol-ok",
                    host_id: "mid-dk-server-2",
                    host_name: Some("dk-server-2"),
                    provider: "claude",
                    crew: Some("sol"),
                    account: Some("sol"),
                    started_at: fail_at + Duration::minutes(5),
                    finished_at: fail_at + Duration::minutes(6),
                    success: true,
                    failure_class: None,
                },
            );
            save_invocation_observation(
                &fixture,
                ObservationFixture {
                    event_id: "evt-overlap",
                    run_id: "jrun-sol-overlap",
                    host_id: "mid-dk-server-2",
                    host_name: Some("dk-server-2"),
                    provider: "codex",
                    crew: Some("sol"),
                    account: Some("sol"),
                    started_at: fail_at - Duration::minutes(1),
                    finished_at: fail_at + Duration::minutes(10),
                    success: true,
                    failure_class: None,
                },
            );

            let server = fixture.server(false);
            let uri = format!("/api/workflows/auto/readiness?workspace={WS}");
            let before = json_ok(server.get(&uri));
            let sol = auth_account_item(
                &before["provider_auth_failures"],
                "dk-server-2",
                "codex",
                "sol",
            );
            assert_eq!(run_ids(sol), vec!["jrun-sol-fail".to_string()]);
            let sol_fix = sol["fix_command"].as_str().unwrap_or_default();
            assert!(
                !sol_fix.contains("()"),
                "empty env list must be suppressed: {sol_fix}"
            );
            let sol_file = auth_account_item(
                &before["provider_auth_failures"],
                "dk-server-2",
                "codex",
                "sol_file",
            );
            let file_fix = sol_file["fix_command"].as_str().unwrap_or_default();
            assert!(
                file_fix.contains("CODEX_API_KEY")
                    && !file_fix.contains("/Users/alice")
                    && !file_fix.contains("()"),
                "file-backed env hint must list variable name without leaking path: {file_fix}"
            );

            // Recovery success using an `@effort` crew tag, then buried under
            // >200 newer unrelated observations so both the crew-name fast path
            // and the initial 200-row scan miss it without bounded paging.
            let recovery_at = fail_at + Duration::minutes(20);
            save_invocation_observation(
                &fixture,
                ObservationFixture {
                    event_id: "evt-sol-recovered",
                    run_id: "jrun-sol-recovered",
                    host_id: "mid-dk-server-2",
                    host_name: Some("dk-server-2"),
                    provider: "codex",
                    crew: Some("sol@high"),
                    account: Some("sol"),
                    started_at: recovery_at,
                    finished_at: recovery_at + Duration::seconds(10),
                    success: true,
                    failure_class: None,
                },
            );
            for idx in 0..215 {
                let ts = recovery_at + Duration::minutes(1) + Duration::seconds(idx);
                let event_id = format!("evt-noise-{idx}");
                let run_id = format!("jrun-noise-{idx}");
                save_invocation_observation(
                    &fixture,
                    ObservationFixture {
                        event_id: &event_id,
                        run_id: &run_id,
                        host_id: "mid-dk-server-1",
                        host_name: Some("dk-server-1"),
                        provider: "claude",
                        crew: Some("opus"),
                        account: None,
                        started_at: ts,
                        finished_at: ts + Duration::seconds(1),
                        success: true,
                        failure_class: None,
                    },
                );
            }
            let after_recovery = json_ok(server.get(&uri));
            assert!(
                !after_recovery["provider_auth_failures"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|item| {
                        item["host"] == "dk-server-2"
                            && item["provider"] == "codex"
                            && item["account"] == "sol"
                    }),
                "later matching recovery behind >200 unrelated events must clear: {}",
                after_recovery["provider_auth_failures"]
            );
            // Other account on the same host stays visible.
            auth_account_item(
                &after_recovery["provider_auth_failures"],
                "dk-server-2",
                "codex",
                "sol_file",
            );

            // Repeat failure after recovery reappears without the older run.
            let repeat_at = recovery_at + Duration::minutes(10);
            save_failed(
                &fixture,
                "jrun-sol-repeat",
                "dk-server-2",
                repeat_at,
                "provider_unavailable",
                "[provider_unavailable] provider=codex account=sol token expired again",
            );
            let after_repeat = json_ok(server.get(&uri));
            let repeated = auth_account_item(
                &after_repeat["provider_auth_failures"],
                "dk-server-2",
                "codex",
                "sol",
            );
            assert_eq!(
                run_ids(repeated),
                vec!["jrun-sol-repeat".to_string()],
                "repeat failure after recovery shows only the new run: {repeated}"
            );
        },
    );
}

#[test]
fn readiness_matches_host_id_and_preserves_explicit_account_boundaries() {
    isolated(
        "provider_auth::readiness_matches_host_id_and_preserves_explicit_account_boundaries",
        || {
            let fixture = codex_account_fixture();
            let now = Utc::now();
            let fail_at = now - Duration::hours(2);
            save_failed(
                &fixture,
                "jrun-sol-fail",
                "dk-server-2",
                fail_at,
                "provider_unavailable",
                "[provider_unavailable] provider=codex account=sol token expired",
            );
            // A JobRunState::Success whose explicit observation says default login
            // (`account: None`) must not clear `account=sol` via the crew-name fallback.
            let mut contradicted = located(
                "dk-server-2",
                fail_at + Duration::minutes(5),
                JobRunState::Success,
                Some("sol"),
            );
            contradicted.run_id = "jrun-sol-default-run".into();
            contradicted.finished_at = Some(fail_at + Duration::minutes(6));
            fixture.save_run(&contradicted);
            save_invocation_observation(
                &fixture,
                ObservationFixture {
                    event_id: "evt-sol-contradicted",
                    run_id: "jrun-sol-default-run",
                    host_id: "mid-dk-server-2",
                    host_name: Some("dk-server-2"),
                    provider: "codex",
                    crew: Some("sol"),
                    account: None,
                    started_at: fail_at + Duration::minutes(5),
                    finished_at: fail_at + Duration::minutes(6),
                    success: true,
                    failure_class: None,
                },
            );
            let server = fixture.server(false);
            let uri = format!("/api/workflows/auto/readiness?workspace={WS}");
            let still_open = json_ok(server.get(&uri));
            assert_eq!(
                run_ids(auth_account_item(
                    &still_open["provider_auth_failures"],
                    "dk-server-2",
                    "codex",
                    "sol"
                )),
                vec!["jrun-sol-fail".to_string()],
                "explicit default-login observation must not clear a crew account"
            );

            // Trusted failed observations (default account, same account, and a
            // different account buried behind >200 unrelated observations) on
            // successful enclosing runs resolved to `sol` must not clear
            // `account=sol` through the crew-name fallback.
            for (run_id, event_id, offset_min, crew_tag, account) in [
                (
                    "jrun-sol-failed-default-obs",
                    "evt-sol-failed-default-obs",
                    7,
                    "sol",
                    None,
                ),
                (
                    "jrun-sol-failed-same-account-obs",
                    "evt-sol-failed-same-account-obs",
                    8,
                    "sol",
                    Some("sol"),
                ),
                (
                    "jrun-sol-failed-paged-obs",
                    "evt-sol-failed-paged-obs",
                    9,
                    "sol@high",
                    Some("sol_file"),
                ),
            ] {
                let mut failed_obs_run = located(
                    "dk-server-2",
                    fail_at + Duration::minutes(offset_min),
                    JobRunState::Success,
                    Some("sol"),
                );
                failed_obs_run.run_id = run_id.into();
                failed_obs_run.finished_at = Some(fail_at + Duration::minutes(offset_min + 1));
                fixture.save_run(&failed_obs_run);
                save_invocation_observation(
                    &fixture,
                    ObservationFixture {
                        event_id,
                        run_id,
                        host_id: "mid-dk-server-2",
                        host_name: Some("dk-server-2"),
                        provider: "codex",
                        crew: Some(crew_tag),
                        account,
                        started_at: fail_at + Duration::minutes(offset_min),
                        finished_at: fail_at + Duration::minutes(offset_min + 1),
                        success: false,
                        failure_class: Some(orbit_types::workflow::ProviderFailureClass::Capacity),
                    },
                );
            }
            for idx in 0..205 {
                let ts = fail_at + Duration::minutes(11) + Duration::seconds(idx);
                let event_id = format!("evt-boundary-noise-{idx}");
                let run_id = format!("jrun-boundary-noise-{idx}");
                save_invocation_observation(
                    &fixture,
                    ObservationFixture {
                        event_id: &event_id,
                        run_id: &run_id,
                        host_id: "mid-dk-server-1",
                        host_name: Some("dk-server-1"),
                        provider: "claude",
                        crew: Some("opus"),
                        account: None,
                        started_at: ts,
                        finished_at: ts + Duration::seconds(1),
                        success: true,
                        failure_class: None,
                    },
                );
            }
            let still_open_after_failed = json_ok(server.get(&uri));
            assert_eq!(
                still_open_after_failed["provider_auth_failures"]
                    .as_array()
                    .unwrap()
                    .len(),
                1,
                "failed observations must not add extra failures or clear account=sol: {}",
                still_open_after_failed["provider_auth_failures"]
            );
            assert_eq!(
                run_ids(auth_account_item(
                    &still_open_after_failed["provider_auth_failures"],
                    "dk-server-2",
                    "codex",
                    "sol"
                )),
                vec!["jrun-sol-fail".to_string()],
                "failed observations on enclosing runs must not clear a crew account"
            );

            // A later success on the same machine_id without machine_name (and
            // without an observation event) clears the failure even when the
            // owner defines `sol` without `env` and the run was created >7d ago.
            let mut same_host_success = located(
                "dk-server-2",
                fail_at + Duration::minutes(20),
                JobRunState::Success,
                Some("sol"),
            );
            same_host_success.run_id = "jrun-sol-same-host-id".into();
            same_host_success.created_at = now - Duration::days(8);
            same_host_success.finished_at = Some(fail_at + Duration::minutes(21));
            same_host_success.executed_on = Some(ExecutionLocation {
                machine_id: "mid-dk-server-2".into(),
                machine_name: None,
            });
            fixture.save_run(&same_host_success);
            let cleared = json_ok(server.get(&uri));
            assert!(
                cleared["provider_auth_failures"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
                "same machine_id success clears the warning: {}",
                cleared["provider_auth_failures"]
            );
        },
    );
}

#[test]
fn readiness_keeps_owner_account_failures_when_the_success_is_observed() {
    isolated(
        "provider_auth::readiness_keeps_owner_account_failures_when_the_success_is_observed",
        || {
            let fixture = codex_account_fixture();
            let now = Utc::now();
            let fail_at = now - Duration::hours(3);
            // Owner defines `sol` without `env`, so its configured account is
            // the default login. `sol_file` sets `env`, so its account is its name.
            save_failed(
                &fixture,
                "jrun-default-fail",
                "dk-server-2",
                fail_at,
                "provider_unavailable",
                "[provider_unavailable] provider=codex token expired",
            );
            save_failed(
                &fixture,
                "jrun-sol-file-fail",
                "dk-server-2",
                fail_at,
                "provider_unavailable",
                "[provider_unavailable] provider=codex account=sol_file token expired",
            );
            // Observed success on `account=sol` must not clear the default login
            // just because the owner configures `sol` without `env`.
            save_observed_success(
                &fixture,
                ObservedSuccess {
                    run_id: "jrun-sol-other-account",
                    event_id: "evt-sol-other-account",
                    host: "dk-server-2",
                    crew: "sol",
                    account: Some("sol"),
                    started_at: fail_at + Duration::minutes(5),
                    success: true,
                },
            );

            let server = fixture.server(false);
            let uri = format!("/api/workflows/auto/readiness?workspace={WS}");
            let after_other_account = json_ok(server.get(&uri));
            assert_eq!(
                run_ids(auth_default_item(
                    &after_other_account["provider_auth_failures"],
                    "dk-server-2",
                    "codex",
                )),
                vec!["jrun-default-fail".to_string()],
                "observed success on account sol must not clear the default login: {}",
                after_other_account["provider_auth_failures"]
            );
            assert_eq!(
                run_ids(auth_account_item(
                    &after_other_account["provider_auth_failures"],
                    "dk-server-2",
                    "codex",
                    "sol_file",
                )),
                vec!["jrun-sol-file-fail".to_string()],
                "observed success on account sol must not clear sol_file: {}",
                after_other_account["provider_auth_failures"]
            );

            // The inverse: owner configures `sol_file` with `env`, and the run's
            // observation succeeded on the default login. That observation clears
            // the default login. It must not clear `sol_file`.
            save_observed_success(
                &fixture,
                ObservedSuccess {
                    run_id: "jrun-sol-file-default-obs",
                    event_id: "evt-sol-file-default-obs",
                    host: "dk-server-2",
                    crew: "sol_file",
                    account: None,
                    started_at: fail_at + Duration::minutes(15),
                    success: true,
                },
            );
            let after_inverse = json_ok(server.get(&uri));
            assert!(
                after_inverse["provider_auth_failures"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|item| !is_default_login(item) || item["host"] != "dk-server-2"),
                "a successful default-login observation clears that account: {}",
                after_inverse["provider_auth_failures"]
            );
            assert_eq!(
                run_ids(auth_account_item(
                    &after_inverse["provider_auth_failures"],
                    "dk-server-2",
                    "codex",
                    "sol_file",
                )),
                vec!["jrun-sol-file-fail".to_string()],
                "observed default-login success must not clear the owner's sol_file account: {}",
                after_inverse["provider_auth_failures"]
            );

            let again_at = fail_at + Duration::minutes(25);
            save_failed(
                &fixture,
                "jrun-default-again",
                "dk-server-2",
                again_at,
                "provider_unavailable",
                "[provider_unavailable] provider=codex token expired again",
            );
            // Failed observations on enclosing successes match the owner's
            // configured account and must not clear it.
            save_observed_success(
                &fixture,
                ObservedSuccess {
                    run_id: "jrun-sol-failed-obs",
                    event_id: "evt-sol-failed-obs",
                    host: "dk-server-2",
                    crew: "sol",
                    account: None,
                    started_at: fail_at + Duration::minutes(35),
                    success: false,
                },
            );
            save_observed_success(
                &fixture,
                ObservedSuccess {
                    run_id: "jrun-sol-file-failed-obs",
                    event_id: "evt-sol-file-failed-obs",
                    host: "dk-server-2",
                    crew: "sol_file",
                    account: Some("sol_file"),
                    started_at: fail_at + Duration::minutes(45),
                    success: false,
                },
            );
            let after_failed = json_ok(server.get(&uri));
            assert_eq!(
                run_ids(auth_default_item(
                    &after_failed["provider_auth_failures"],
                    "dk-server-2",
                    "codex",
                )),
                vec!["jrun-default-again".to_string()],
                "a failed observation must not clear the owner's default login: {}",
                after_failed["provider_auth_failures"]
            );
            assert_eq!(
                run_ids(auth_account_item(
                    &after_failed["provider_auth_failures"],
                    "dk-server-2",
                    "codex",
                    "sol_file",
                )),
                vec!["jrun-sol-file-fail".to_string()],
                "a failed observation must not clear the owner's sol_file account: {}",
                after_failed["provider_auth_failures"]
            );

            // Observation-free successes still clear the owner's configured account.
            let mut unobserved_sol = located(
                "dk-server-2",
                fail_at + Duration::minutes(55),
                JobRunState::Success,
                Some("sol"),
            );
            unobserved_sol.run_id = "jrun-sol-unobserved".into();
            unobserved_sol.finished_at = Some(fail_at + Duration::minutes(56));
            fixture.save_run(&unobserved_sol);
            let after_unobserved_sol = json_ok(server.get(&uri));
            assert!(
                after_unobserved_sol["provider_auth_failures"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|item| !is_default_login(item) || item["host"] != "dk-server-2"),
                "an observation-free sol success still clears the default login: {}",
                after_unobserved_sol["provider_auth_failures"]
            );
            assert_eq!(
                run_ids(auth_account_item(
                    &after_unobserved_sol["provider_auth_failures"],
                    "dk-server-2",
                    "codex",
                    "sol_file",
                )),
                vec!["jrun-sol-file-fail".to_string()],
                "an observation-free sol success must not clear sol_file: {}",
                after_unobserved_sol["provider_auth_failures"]
            );

            let mut unobserved_file = located(
                "dk-server-2",
                fail_at + Duration::minutes(65),
                JobRunState::Success,
                Some("sol_file"),
            );
            unobserved_file.run_id = "jrun-sol-file-unobserved".into();
            unobserved_file.finished_at = Some(fail_at + Duration::minutes(66));
            fixture.save_run(&unobserved_file);
            let cleared = json_ok(server.get(&uri));
            assert!(
                cleared["provider_auth_failures"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
                "an observation-free sol_file success still clears that account: {}",
                cleared["provider_auth_failures"]
            );
        },
    );
}

#[test]
fn readiness_preserves_auth_warning_past_observation_scan_caps() {
    isolated(
        "provider_auth::readiness_preserves_auth_warning_past_observation_scan_caps",
        || {
            let fixture = codex_account_fixture();
            let now = Utc::now();
            let fail_at = now - Duration::hours(6);
            // Owner defines `sol` without `env`, so its configured account is
            // the default login.
            save_failed(
                &fixture,
                "jrun-default-fail",
                "dk-server-2",
                fail_at,
                "provider_unavailable",
                "[provider_unavailable] provider=codex token expired",
            );
            save_failed(
                &fixture,
                "jrun-sol-account-fail",
                "dk-server-2",
                fail_at,
                "provider_unavailable",
                "[provider_unavailable] provider=codex account=sol token expired",
            );
            // Later enclosing success for `sol` whose trusted observation ran
            // on a distinct account (`sol_other`).
            save_observed_success(
                &fixture,
                ObservedSuccess {
                    run_id: "jrun-sol-other-account",
                    event_id: "evt-sol-other-account",
                    host: "dk-server-2",
                    crew: "sol",
                    account: Some("sol_other"),
                    started_at: fail_at + Duration::minutes(5),
                    success: true,
                },
            );
            // Another enclosing success with a trusted observation for
            // `sol_file`, also buried past both scan caps.
            save_observed_success(
                &fixture,
                ObservedSuccess {
                    run_id: "jrun-sol-other-account-sol-file",
                    event_id: "evt-sol-other-account-sol-file",
                    host: "dk-server-2",
                    crew: "sol",
                    account: Some("sol_file"),
                    started_at: fail_at + Duration::minutes(6),
                    success: true,
                },
            );
            // Bury the stored observations under 4,200 newer completed
            // invocation events (200 for `sol` on another host, filling the
            // per-crew lookup, plus 4,000 unrelated events, filling the
            // initial 200-row scan and all 20 fallback pages of 200). Their
            // parent runs stay `Running` so the successful-run page still
            // contains `jrun-sol-other-account`.
            let ws = WS;
            let obs_insert_params = |obs: ObservationFixture<'_>| {
                use orbit_types::workflow::{V2AuditEnvelope, V2AuditEvent, V2AuditEventKind};
                let event = V2AuditEvent {
                    envelope: V2AuditEnvelope {
                        schema_version: 2,
                        event_type: "provider.invocation.observed".into(),
                        event_id: obs.event_id.into(),
                        ts: obs.finished_at,
                        run_id: obs.run_id.into(),
                        agent_identity: "fixture".into(),
                        parent_event_id: None,
                        workspace_path: None,
                    },
                    kind: V2AuditEventKind::ProviderInvocationObserved {
                        provider: obs.provider.into(),
                        crew: obs.crew.map(str::to_string),
                        account: obs.account.map(str::to_string),
                        started_at: obs.started_at,
                        finished_at: obs.finished_at,
                        success: obs.success,
                        failure_class: obs.failure_class,
                    },
                };
                orbit_core::test_support::V2AuditEventInsertParams {
                    workspace_id: ws.into(),
                    event_id: obs.event_id.into(),
                    source: "v2_envelope".into(),
                    schema_version: 2,
                    event_type: "provider.invocation.observed".into(),
                    ts: obs.finished_at,
                    run_id: obs.run_id.into(),
                    agent_identity: "fixture".into(),
                    parent_event_id: None,
                    workspace_path: None,
                    payload_json: serde_json::to_string(&event).unwrap(),
                }
            };
            fixture
                .runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .write(|tx| {
                    for idx in 0..4200i64 {
                        let is_sol_noise = idx < 200;
                        let (provider, crew, account) = if is_sol_noise {
                            ("codex", Some("sol"), Some("sol"))
                        } else {
                            ("claude", Some("opus"), None)
                        };
                        let started = fail_at + Duration::minutes(10) + Duration::seconds(idx);
                        let finished = started + Duration::milliseconds(500);
                        let event_id = format!("evt-crowd-{idx}");
                        let run_id = format!("jrun-crowd-{idx}");
                        let mut run = located("dk-server-1", started, JobRunState::Running, crew);
                        run.run_id = run_id.clone();
                        run.finished_at = Some(finished);
                        tx.job_run().put(ws, &run, None)?;
                        tx.v2_audit()
                            .insert(&obs_insert_params(ObservationFixture {
                                event_id: &event_id,
                                run_id: &run_id,
                                host_id: "mid-dk-server-1",
                                host_name: Some("dk-server-1"),
                                provider,
                                crew,
                                account,
                                started_at: started,
                                finished_at: finished,
                                success: true,
                                failure_class: None,
                            }))?;
                    }
                    Ok(())
                })
                .unwrap();

            let server = fixture.server(false);
            let uri = format!("/api/workflows/auto/readiness?workspace={WS}");
            let crowded = json_ok(server.get(&uri));
            assert_eq!(
                run_ids(auth_default_item(
                    &crowded["provider_auth_failures"],
                    "dk-server-2",
                    "codex",
                )),
                vec!["jrun-default-fail".to_string()],
                "buried observation on another account must not clear default login: {}",
                crowded["provider_auth_failures"]
            );
            assert_eq!(
                run_ids(auth_account_item(
                    &crowded["provider_auth_failures"],
                    "dk-server-2",
                    "codex",
                    "sol",
                )),
                vec!["jrun-sol-account-fail".to_string()],
                "buried observation on another account must not clear account=sol via crew name: {}",
                crowded["provider_auth_failures"]
            );

            // A buried matching successful invocation still clears its own
            // account without clearing the default login.
            save_observed_success(
                &fixture,
                ObservedSuccess {
                    run_id: "jrun-sol-buried-recovery",
                    event_id: "evt-sol-buried-recovery",
                    host: "dk-server-2",
                    crew: "sol",
                    account: Some("sol"),
                    started_at: fail_at + Duration::minutes(7),
                    success: true,
                },
            );
            let after_buried_recovery = json_ok(server.get(&uri));
            assert!(
                after_buried_recovery["provider_auth_failures"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|item| {
                        !(item["host"] == "dk-server-2"
                            && item["provider"] == "codex"
                            && item["account"] == "sol")
                    }),
                "buried matching successful observation must clear account=sol: {}",
                after_buried_recovery["provider_auth_failures"]
            );
            assert_eq!(
                run_ids(auth_default_item(
                    &after_buried_recovery["provider_auth_failures"],
                    "dk-server-2",
                    "codex",
                )),
                vec!["jrun-default-fail".to_string()],
                "buried recovery for account=sol must not clear default login: {}",
                after_buried_recovery["provider_auth_failures"]
            );

            // A genuinely observation-free success still clears the matching
            // owner-configured account.
            let mut unobserved = located(
                "dk-server-2",
                fail_at + Duration::minutes(9),
                JobRunState::Success,
                Some("sol"),
            );
            unobserved.run_id = "jrun-sol-unobserved".into();
            unobserved.finished_at = Some(fail_at + Duration::minutes(9) + Duration::seconds(30));
            fixture.save_run(&unobserved);
            let cleared = json_ok(server.get(&uri));
            assert!(
                cleared["provider_auth_failures"]
                    .as_array()
                    .unwrap()
                    .is_empty(),
                "observation-free success still clears the owner-configured account: {}",
                cleared["provider_auth_failures"]
            );

            // When a single enclosing success reaches the bounded per-run
            // observation cap, readiness does not treat it as observation-free.
            let late_fail_at = now - Duration::hours(2);
            save_failed(
                &fixture,
                "jrun-default-truncated",
                "dk-server-2",
                late_fail_at,
                "provider_unavailable",
                "[provider_unavailable] provider=codex token expired again",
            );
            let mut truncated_run = located(
                "dk-server-2",
                late_fail_at + Duration::minutes(5),
                JobRunState::Success,
                Some("sol"),
            );
            truncated_run.run_id = "jrun-sol-truncated".into();
            truncated_run.finished_at = Some(late_fail_at + Duration::minutes(10));
            fixture.save_run(&truncated_run);
            fixture
                .runtime
                .stored()
                .sqlite_store()
                .unwrap()
                .write(|tx| {
                    for idx in 0..200i64 {
                        let started = late_fail_at + Duration::minutes(5) + Duration::seconds(idx);
                        let finished = started + Duration::milliseconds(500);
                        let event_id = format!("evt-trunc-{idx}");
                        tx.v2_audit()
                            .insert(&obs_insert_params(ObservationFixture {
                                event_id: &event_id,
                                run_id: "jrun-sol-truncated",
                                host_id: "mid-dk-server-2",
                                host_name: Some("dk-server-2"),
                                provider: "claude",
                                crew: Some("opus"),
                                account: None,
                                started_at: started,
                                finished_at: finished,
                                success: true,
                                failure_class: None,
                            }))?;
                    }
                    Ok(())
                })
                .unwrap();
            let after_truncated = json_ok(server.get(&uri));
            assert_eq!(
                run_ids(auth_default_item(
                    &after_truncated["provider_auth_failures"],
                    "dk-server-2",
                    "codex",
                )),
                vec!["jrun-default-truncated".to_string()],
                "run hitting per-run observation cap must not clear default login via fallback: {}",
                after_truncated["provider_auth_failures"]
            );
        },
    );
}

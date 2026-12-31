//! First failures through the real producer, authenticated adapter and owner.

mod bounded;
mod cancelled;
mod dependency_class;
mod diagnostic;
mod handoff_step;
mod hold;
mod infrastructure;
mod rate_limit;
mod unreadable_log;

use orbit_engine::test_support::impl_test_host;
use orbit_engine::{HostEnvironment, ReviewGate, RuntimeHostRunSettings};
use orbit_types::task::Task;
use orbit_types::workflow::{CI_RERUN_RESERVED_EVENT, CiRerunPlan, CiRerunRoot};

use super::*;

// Each case is refused under both the step-grouped and the raw
// (timestamp-prefixed) log fallback, in its own fresh row. The 62 independent
// rows were one serial carrier that alone set its CI partition's floor
// (100-129 s hosted, ORB-25328). Thirteen carriers let nextest spread them
// across slots and partitions; thirteen, one more than NEXTEST_PARTITIONS, so
// every other test in this binary keeps its count partition.
macro_rules! dependency_adapter_refusal_carriers {
    ($($name:ident: [$($case:literal),+ $(,)?];)+) => {$(
        #[test]
        fn $name() {
            assert_dependency_adapter_refusals(
                concat!("ci_rerun::", stringify!($name)),
                &[$($case),+],
            );
        }
    )+};
}

const WORKFLOW: &str = r#"name: CI
on: [push, pull_request]
jobs:
  leaf:
    name: test
    runs-on: ubuntu-latest
    steps:
      - name: Tests
        run: echo tests
  waiter:
    name: lint
    runs-on: ubuntu-latest
    steps:
      - name: Check out producer
        uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1
        with:
          ref: ${{ github.event.pull_request.base.sha || github.sha }}
          path: .workflow
          persist-credentials: false
      - name: Wait
        working-directory: .workflow
        shell: /usr/bin/python3 -I {0}
        env:
          ORBIT_DEPENDENCY_EXECUTION: isolated-source-v1
          ORBIT_DEPENDENCY_JOB_NAME: lint
          ORBIT_DEPENDENCY_STEP: Wait
          ORBIT_DEPENDENCY_PRODUCER: scripts/ci-await-jobs.py
          ORBIT_DEPENDENCY_PRODUCER_SHA: ${{ github.event.pull_request.base.sha || github.sha }}
        run: python3 scripts/ci-await-jobs.py --job test
      - name: Own check
        if: always()
        run: echo own check
  independent:
    name: independent
    runs-on: ubuntu-latest
    steps:
      - name: Tests
        run: echo independent check
"#;

type ReadMatcher = fn(&str, &Value) -> bool;

struct ClaimedRetry<'a> {
    inner: &'a DeliveryHost,
    context: orbit_engine::HandoffLandingContext,
    steps: Mutex<Vec<orbit_engine::HandoffLandingStep>>,
    /// The host data root; empty keeps no completed-job log cache.
    data_root: PathBuf,
    waits: Mutex<Vec<Value>>,
    /// Lose the policy read made just before the merge to the network.
    lose_final_policy_read: bool,
    /// Lose matching verdict reads after a rerun has been requested.
    lose_read_after_rerun: Mutex<Option<ReadMatcher>>,
    /// A rerun was requested in this host.
    rerun_requested: std::sync::atomic::AtomicBool,
    /// The merge-method lookup ran, so the next policy read is that one.
    merge_method_read: std::sync::atomic::AtomicBool,
    /// The evidence of each recorded stop.
    stops: Mutex<Vec<Value>>,
}

impl_test_host! { impl Dispatch for ClaimedRetry<'_> {} }

impl_test_host! {
    impl HostEnvironment for ClaimedRetry<'_> {
        fn run_private_vcs_operation(&self, operation: &str, input: Value) -> Res<Value> {
            if operation == "pr.merge" {
                assert_eq!(
                    input["reviewed_head_sha"],
                    self.context.candidate.candidate.commit
                );
                fs::write(
                    self.inner.repo.parent().unwrap().join("forge/retry-merged"),
                    b"merged",
                )
                .unwrap();
                return Ok(json!({"landed_commit":self.context.candidate.candidate.commit}));
            }
            if operation == "ci.rerun_failed" {
                self.rerun_requested
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            if self
                .rerun_requested
                .load(std::sync::atomic::Ordering::SeqCst)
                && locked(&self.lose_read_after_rerun)
                    .as_ref()
                    .is_some_and(|matches| matches(operation, &input))
            {
                return Err(orbit_common::OrbitError::PrivateVcs(Box::new(
                    orbit_common::PrivateVcsFailure {
                        operation: operation.into(),
                        class: orbit_common::PrivateVcsFailureClass::TransientObservation,
                        message: "net/http: TLS handshake timeout".into(),
                        read_throttle: None,
                    },
                )));
            }
            if operation == "pr.merge_capabilities" {
                self.merge_method_read
                    .store(true, std::sync::atomic::Ordering::SeqCst);
            }
            if self.lose_final_policy_read
                && self
                    .merge_method_read
                    .load(std::sync::atomic::Ordering::SeqCst)
                && operation == "pr.required_checks"
                && input["policy_rest_only"] == true
            {
                return Err(orbit_common::OrbitError::PrivateVcs(Box::new(
                    orbit_common::PrivateVcsFailure {
                        operation: operation.into(),
                        class: orbit_common::PrivateVcsFailureClass::TransientObservation,
                        message: "net/http: TLS handshake timeout".into(),
                        read_throttle: None,
                    },
                )));
            }
            HostEnvironment::run_private_vcs_operation(self.inner, operation, input)
        }
    }
}

impl_test_host! {
    impl RuntimeHostRunSettings for ClaimedRetry<'_> {
        fn run_settings(&self) -> std::sync::Arc<orbit_engine::RunSettings> {
            std::sync::Arc::new(orbit_engine::RunSettings {
                execution: orbit_engine::ExecutionSettings::resolve(&orbit_common::Env::capture()),
                repo_root: Some(self.inner.repo.to_string_lossy().into_owned()),
                data_root: self.data_root.clone(),
                pr_config: RuntimeHostRunSettings::run_settings(self.inner).pr_config.clone(),
                ..orbit_engine::RunSettings::default()
            })
        }
    }
}

impl_test_host! {
    impl RunLifecycle for ClaimedRetry<'_> {
        fn get_task(&self, task: &str) -> Res<Task> {
            RunLifecycle::get_task(self.inner, task)
        }

        fn get_task_history(&self, task: &str) -> Res<Vec<TaskHistoryEntry>> {
            Ok(self.inner.history(task))
        }
    }
}

impl_test_host! { impl Recovery for ClaimedRetry<'_> {} }

impl_test_host! {
    impl ReviewGate for ClaimedRetry<'_> {
        fn handoff_landing_context(&self, _: &str) -> Res<orbit_engine::HandoffLandingContext> {
            Ok(self.context.clone())
        }

        fn record_handoff_landing(&self, update: &orbit_engine::HandoffLandingUpdate) -> Res<()> {
            locked(&self.steps).push(update.step.clone());
            if matches!(update.step, orbit_engine::HandoffLandingStep::Stop { .. }) {
                locked(&self.stops).push(serde_json::from_str(&update.evidence).unwrap());
            }
            Ok(())
        }

        fn record_handoff_landing_wait(&self, _: &str, note: &str) -> Res<()> {
            locked(&self.waits).push(serde_json::from_str(note).unwrap_or(Value::Null));
            Ok(())
        }

        fn record_handoff_landing_history(&self, _: &str, event: &str, note: &str) -> Res<()> {
            locked(&self.inner.history)
                .entry(TASK_ID.into())
                .or_default()
                .push(TaskHistoryEntry {
                    actor: None,
                    at: Utc::now(),
                    by: "system".into(),
                    event: event.into(),
                    note: Some(note.into()),
                    from_status: None,
                    to_status: None,
                    operation_id: None,
                    decision: None,
                    surface: None,
                    caller: None,
                });
            Ok(())
        }

        fn admit_ci_rerun(
            &self,
            tasks: &[String],
            handoff: Option<&str>,
            plan: &CiRerunPlan,
            now_ms: u64,
        ) -> Res<orbit_types::workflow::CiRerunAdmission> {
            ReviewGate::admit_ci_rerun(self.inner, tasks, handoff, plan, now_ms)
        }

        fn claim_ci_rerun_second_send(
            &self,
            tasks: &[String],
            handoff: Option<&str>,
            plan: &CiRerunPlan,
            now_ms: u64,
        ) -> Res<bool> {
            ReviewGate::claim_ci_rerun_second_send(self.inner, tasks, handoff, plan, now_ms)
        }
    }
}

pub(super) fn fixture(row: &Path) -> (Fixture, DeliveryHost, Value) {
    fixture_with_source(row, WORKFLOW)
}

fn fixture_with_source(row: &Path, workflow: &str) -> (Fixture, DeliveryHost, Value) {
    let mut fx = Fixture::new(row);
    let helper = fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/ci-await-jobs.py"),
    )
    .unwrap();
    fx.commit_files_on_base(&[
        (".github/workflows/retry.yml", workflow),
        ("scripts/ci-await-jobs.py", &helper),
        ("src/stable", "stable\n"),
    ]);
    fx.git(&["rebase", BASE]);
    fx.git(&["push", "--force-with-lease", "origin", BRANCH]);
    fx.candidate = fx.head();
    fx.base_sha = fx.git(&["rev-parse", BASE]);
    let host = DeliveryHost::new(&fx.repo, TaskStatus::Review);
    open_for_completion(&fx, &host);
    let tree = fx.git(&["rev-parse", &format!("{}^{{tree}}", fx.candidate)]);
    let merge = fx.git(&[
        "commit-tree",
        &tree,
        "-p",
        &fx.base_sha,
        "-p",
        &fx.candidate,
        "-m",
        "event merge",
    ]);
    let config = json!({"head":fx.candidate,"base":fx.base_sha,"merge":merge,"workspace":fx.repo});
    fs::write(
        fx.forge.join("retry-config.json"),
        serde_json::to_vec(&config).unwrap(),
    )
    .unwrap();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/engine/pr_landing/ci_rerun_gh.py"),
        fx.forge.join("retry-gh.py"),
    )
    .unwrap();
    let mut producer = Command::new("python3");
    producer
        .args([
            "-I",
            path_str(&fx.repo.join("scripts/ci-await-jobs.py")),
            "--job",
            "test",
            "--timeout-seconds",
            "5",
        ])
        .current_dir(&fx.repo)
        .env("GITHUB_REPOSITORY", "orbit/test")
        .env("GITHUB_RUN_ID", "700")
        .env("GITHUB_RUN_ATTEMPT", "1")
        .env("GITHUB_SHA", &merge)
        .env("GITHUB_JOB", "waiter")
        .env("ORBIT_DEPENDENCY_PRODUCER_SHA", &fx.base_sha)
        .env("ORBIT_DEPENDENCY_EXECUTION", "isolated-source-v1")
        .env(
            "GITHUB_WORKFLOW_REF",
            "orbit/test/.github/workflows/retry.yml@refs/pull/42/merge",
        )
        .env("ORBIT_DEPENDENCY_JOB_NAME", "lint")
        .env("ORBIT_DEPENDENCY_STEP", "Wait");
    let output = run_bounded_capped(&mut producer, Duration::from_secs(15), 64 * 1024).unwrap();
    assert!(
        !output.status.success(),
        "the real producer must report the dependency failure"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with("orbit-dependency-evidence:")),
        "{stdout}"
    );
    let waiter = stdout
        .lines()
        .map(|line| format!("lint\tWait\t{line}\n"))
        .collect::<String>();
    fs::write(fx.forge.join("retry-log-1001"), waiter).unwrap();
    fs::write(
        fx.forge.join("retry-log-1000"),
        "test\tTests\terror: source failure at src/stable:1:1\n",
    )
    .unwrap();
    let request = json!({"workspace_path":fx.repo,"pr":"42","head_sha":fx.candidate,"head_branch":BRANCH,"base_branch":BASE,"accepted_base":fx.base_sha,"run_id":700,"roots":[CiRerunRoot {job_id:1000,check:"CI / test".into(),classification:"flaky".into(),signature:"error: source failure at src/stable:<n>:<n>".into()}],"deadline_ms":9_999_999_999_999_u64});
    (fx, host, request)
}

#[test]
fn first_dependency_failure_repairs_without_owner_rerun() {
    isolated(
        "ci_rerun::first_dependency_failure_repairs_without_owner_rerun",
        |sandbox| {
            let (fx, host, request) = fixture(sandbox);
            let plan =
                run_private_vcs_operation(&orbit_common::Env::capture(), "ci.rerun_plan", &request)
                    .unwrap();
            assert_eq!(plan["plan"]["failed_jobs"].as_array().unwrap().len(), 2);
            let mut input = fx.complete_ungated_input();
            input["auto_fix"] = json!(true);
            input["completion"] = json!("review");
            let reads = fx
                .forge_calls()
                .iter()
                .filter(|call| call.as_str() == "pr view")
                .count();
            let error =
                complete_with_logical_clock(&host, &input).expect_err("first-poll source repair");
            assert!(
                orbit_types::workflow::is_pr_auto_fix_check_repair(&error.to_string()),
                "{error}"
            );
            assert_eq!(
                fx.forge_calls()
                    .iter()
                    .filter(|call| call.as_str() == "pr view")
                    .count()
                    - reads,
                1
            );
            assert!(fx.forge_lines("retry-sends").is_empty());
            assert!(
                !host
                    .history(TASK_ID)
                    .iter()
                    .any(|entry| entry.event == CI_RERUN_RESERVED_EVENT)
            );
            assert_eq!(
                pr_auto_fix_attempts(&host.history(TASK_ID), "42")
                    .unwrap()
                    .len(),
                1
            );
        },
    );
}

dependency_adapter_refusal_carriers! {
    dependency_adapter_refuses_incomplete_or_forged_evidence_01: ["incomplete", "changed_helper", "changed_workflow"];
    dependency_adapter_refuses_incomplete_or_forged_evidence_02: ["wrong_app", "wrong_root_check", "wrong_root_job"];
    dependency_adapter_refuses_incomplete_or_forged_evidence_03: ["printed_record", "own_step", "unread"];
    dependency_adapter_refuses_incomplete_or_forged_evidence_04: ["wrong_repository", "wrong_step_name", "wrong_dependency_outcome"];
    dependency_adapter_refuses_incomplete_or_forged_evidence_05: ["dispatch", "wrong_branch", "wrong_run"];
    dependency_adapter_refuses_incomplete_or_forged_evidence_06: ["pending", "wrong_execution"];
    dependency_adapter_refuses_incomplete_or_forged_evidence_07: ["wrong_producer", "wrong_dependency"];
    dependency_adapter_refuses_incomplete_or_forged_evidence_08: ["truncated", "foreign_event"];
    dependency_adapter_refuses_incomplete_or_forged_evidence_09: ["wrong_pr", "wrong_head"];
    dependency_adapter_refuses_incomplete_or_forged_evidence_10: ["wrong_attempt", "wrong_job"];
    dependency_adapter_refuses_incomplete_or_forged_evidence_11: ["wrong_step", "legacy"];
    dependency_adapter_refuses_incomplete_or_forged_evidence_12: ["ambient_execution", "missing_execution_contract"];
    dependency_adapter_refuses_incomplete_or_forged_evidence_13: ["own_failure", "independent"];
}

/// Refuse each case's forged or incomplete evidence, in a fresh row, without
/// sending a retry or recording an auto-fix attempt.
fn assert_dependency_adapter_refusals(test: &str, cases: &[&str]) {
    isolated(test, |sandbox| {
        for raw in [false, true] {
            for &case in cases {
                in_fresh_row(sandbox, |row| {
                    let (fx, host, mut request) = fixture(row);
                    let mut config: Value = serde_json::from_slice(
                        &fs::read(fx.forge.join("retry-config.json")).unwrap(),
                    )
                    .unwrap();
                    match case {
                        "incomplete" => config["incomplete"] = json!(true),
                        "changed_helper" => config["changed_helper"] = json!(true),
                        "changed_workflow" => config["changed_workflow"] = json!(true),
                        "wrong_app" => config["wrong_app"] = json!(true),
                        "wrong_root_check" => request["roots"][0]["check"] = json!("CI / other"),
                        "wrong_root_job" => request["roots"][0]["job_id"] = json!(1005),
                        "own_step" => config["own_step"] = json!(true),
                        "unread" => {
                            fs::write(fx.forge.join("retry-log-1000"), b"").unwrap();
                        }
                        "dispatch" => config["run_override"] = json!({"event":"workflow_dispatch"}),
                        "wrong_branch" => config["run_override"] = json!({"head_branch":"foreign"}),
                        "wrong_run" => config["run_override"] = json!({"id":702}),
                        "pending" => {
                            config["run_override"] =
                                json!({"status":"in_progress","conclusion":null})
                        }
                        "printed_record" => {
                            let path = fx.forge.join("retry-log-1001");
                            let old = fs::read_to_string(&path).unwrap();
                            let record = old
                                .lines()
                                .find_map(|line| {
                                    line.split_once("orbit-dependency-evidence:")
                                        .map(|(_, body)| body)
                                })
                                .unwrap();
                            fs::write(path,format!("lint\tWait\t##[group]Run echo 'orbit-dependency-evidence:{record}'\nlint\tWait\t##[endgroup]\nlint\tWait\terror: own failure\n")).unwrap();
                        }
                        "truncated" => {
                            fs::write(
                                fx.forge.join("retry-log-1001"),
                                format!("lint\tWait\t{}\n", "x".repeat(70 * 1024)),
                            )
                            .unwrap();
                        }
                        "foreign_event" => config["run_override"] = json!({"event":"push"}),
                        "independent" => {
                            config["candidate"] = json!(true);
                            fs::write(fx.forge.join("retry-log-1002"),"independent\tTests\terror: genuine candidate failure at src/feature.txt:1:1\n").unwrap();
                        }
                        _ => {
                            let path = fx.forge.join("retry-log-1001");
                            let log = fs::read_to_string(&path).unwrap();
                            let mut records = log
                                .lines()
                                .filter_map(|line| {
                                    line.split_once("orbit-dependency-evidence:").map(
                                        |(_, json)| serde_json::from_str::<Value>(json).unwrap(),
                                    )
                                })
                                .collect::<Vec<_>>();
                            let record = &mut records[0];
                            match case {
                                "wrong_pr" => {
                                    record["workflow_ref"] = json!(
                                        "orbit/test/.github/workflows/retry.yml@refs/pull/43/merge"
                                    )
                                }
                                "wrong_head" => record["head_sha"] = json!("a".repeat(40)),
                                "wrong_attempt" => record["run_attempt"] = json!(2),
                                "wrong_job" => record["source"]["job_id"] = json!(1005),
                                "wrong_step" => record["source"]["step_number"] = json!(5),
                                "legacy" => record["schema_version"] = json!(0),
                                "ambient_execution" => {
                                    record["execution_contract"] = json!("ambient")
                                }
                                "missing_execution_contract" => {
                                    record.as_object_mut().unwrap().remove("execution_contract");
                                }
                                "wrong_execution" => record["execution_sha"] = json!(fx.candidate),
                                "wrong_repository" => record["repository"] = json!("foreign/repo"),
                                "wrong_step_name" => {
                                    record["source"]["step_name"] = json!("Own failure")
                                }
                                "wrong_dependency_outcome" => {
                                    record["dependencies"][0]["conclusion"] = json!("success")
                                }
                                "wrong_producer" => record["producer_sha"] = json!(fx.candidate),
                                "wrong_dependency" => {
                                    record["dependencies"][0]["job_id"] = json!(1005)
                                }
                                "own_failure" => record["kind"] = json!("own_failure"),
                                _ => unreachable!(),
                            }
                            fs::write(
                                path,
                                format!("lint\tWait\torbit-dependency-evidence:{record}\n"),
                            )
                            .unwrap();
                        }
                    }
                    fs::write(
                        fx.forge.join("retry-config.json"),
                        serde_json::to_vec(&config).unwrap(),
                    )
                    .unwrap();
                    bounded::bounded_logs(&fx, raw);
                    assert!(
                        run_private_vcs_operation(
                            &orbit_common::Env::capture(),
                            "ci.rerun_plan",
                            &request
                        )
                        .is_err(),
                        "{case}"
                    );
                    assert!(fx.forge_lines("retry-sends").is_empty(), "{case}");
                    assert!(
                        pr_auto_fix_attempts(&host.history(TASK_ID), "42")
                            .unwrap()
                            .is_empty()
                    );
                });
            }
        }
    });
}

#[test]
fn reserved_owner_retry_never_resends_an_unknown_reply() {
    isolated(
        "ci_rerun::reserved_owner_retry_never_resends_an_unknown_reply",
        |sandbox| {
            let (fx, host, _) = fixture(sandbox);
            fs::write(
                fx.forge.join("retry-log-1000"),
                "test\tTests\terror: TLS handshake timeout\n",
            )
            .unwrap();
            let mut config: Value =
                serde_json::from_slice(&fs::read(fx.forge.join("retry-config.json")).unwrap())
                    .unwrap();
            config["reply"] = json!("unknown");
            fs::write(
                fx.forge.join("retry-config.json"),
                serde_json::to_vec(&config).unwrap(),
            )
            .unwrap();
            let mut input = fx.complete_ungated_input();
            input["auto_fix"] = json!(true);
            input["completion"] = json!("review");
            input["max_wait_seconds"] = json!(10);
            for _ in 0..2 {
                assert!(complete_with_logical_clock(&host, &input).is_err());
            }
            assert_eq!(fx.forge_lines("retry-sends").len(), 1);
            assert_eq!(
                host.history(TASK_ID)
                    .iter()
                    .filter(|entry| entry.event == CI_RERUN_RESERVED_EVENT)
                    .count(),
                1
            );
            assert!(
                !host
                    .history(TASK_ID)
                    .iter()
                    .any(|entry| entry.event == "ci_check_rerun")
            );
            assert!(
                pr_auto_fix_attempts(&host.history(TASK_ID), "42")
                    .unwrap()
                    .is_empty()
            );
        },
    );
}

fn claimed<'a>(fx: &Fixture, host: &'a DeliveryHost) -> ClaimedRetry<'a> {
    let mut candidate = orbit_engine::observe_candidate(
        &orbit_common::Env::capture(),
        orbit_engine::CandidateCheckout {
            workspace_path: &fx.repo,
            source: Some(BRANCH),
            base_branch: BASE,
            landing_branch: BASE,
            delivery: HandoffDelivery::PullRequest { number: 42 },
            fallback_repository: "ws_owner",
            base_sync: BaseSyncMode::Local,
        },
    )
    .unwrap();
    candidate.repository = "orbit/test".into();
    ClaimedRetry {
        inner: host,
        context: orbit_engine::HandoffLandingContext {
            security_state_review_required: false,
            handoff_id: "handoff-retry".into(),
            task_id: TASK_ID.into(),
            claim_id: "claim-retry".into(),
            producing_run_id: "run-1".into(),
            candidate,
            unresolved_merge_intent: None,
            workspace_path: fx.repo.clone(),
            owed_hosted_checks: vec![],
            automatic_repair_spent: false,
            automatic_retries_spent: false,
            operator_approved: false,
            approved_hold: None,
            owner_distributed_completion_done: false,
            earlier_recorded_pull_requests: Vec::new(),
        },
        steps: Mutex::default(),
        data_root: PathBuf::new(),
        waits: Mutex::default(),
        lose_final_policy_read: false,
        lose_read_after_rerun: Mutex::default(),
        rerun_requested: Default::default(),
        merge_method_read: Default::default(),
        stops: Mutex::default(),
    }
}

fn land_claimed_retry(host: &ClaimedRetry<'_>) -> Res<Value> {
    with_completion_clock(|| {
        execute_deterministic_action(
            host,
            "handoff_land",
            &json!({}),
            &json!({"handoff_id":"handoff-retry","task_id":TASK_ID,"run_id":RUN_ID,"max_wait_seconds":10,"poll_interval_seconds":5}),
            false,
            &HashMap::new(),
            None,
        )
    })
}

#[test]
fn first_dependency_failure_reruns_before_claimed_landing_repair() {
    isolated(
        "ci_rerun::first_dependency_failure_reruns_before_claimed_landing_repair",
        |sandbox| {
            let (fx, host, _) = fixture(sandbox);
            let claimed = claimed(&fx, &host);
            let result = with_completion_clock(|| {
                execute_deterministic_action(
                    &claimed,
                    "handoff_land",
                    &json!({}),
                    &json!({"handoff_id":"handoff-retry","task_id":TASK_ID,"run_id":RUN_ID,"max_wait_seconds":30,"poll_interval_seconds":5}),
                    false,
                    &HashMap::new(),
                    None,
                )
            });
            assert!(result.is_ok(), "{result:?}; {:?}", locked(&claimed.steps));
            assert_eq!(
                fx.forge_lines("retry-sends"),
                vec!["run rerun 700 --failed"]
            );
            assert!(
                host.history(TASK_ID)
                    .iter()
                    .any(|entry| entry.event == CI_RERUN_RESERVED_EVENT)
            );
            assert!(
                pr_auto_fix_attempts(&host.history(TASK_ID), "42")
                    .unwrap()
                    .is_empty()
            );
        },
    );
}

/// A rerun is an external write, so the run's own transport retry is ruled
/// out; the lost read must still leave a waiting gate and no merge intent.
#[test]
fn a_final_base_read_lost_after_a_rerun_holds_behind_the_forge_gate() {
    isolated(
        "ci_rerun::a_final_base_read_lost_after_a_rerun_holds_behind_the_forge_gate",
        |sandbox| {
            let (fx, host, _) = fixture(sandbox);
            let mut claimed = claimed(&fx, &host);
            claimed.lose_final_policy_read = true;
            let error = with_completion_clock(|| {
                execute_deterministic_action(
                    &claimed,
                    "handoff_land",
                    &json!({}),
                    &json!({"handoff_id":"handoff-retry","task_id":TASK_ID,"run_id":RUN_ID,
                        "max_wait_seconds":30,"poll_interval_seconds":5}),
                    false,
                    &HashMap::new(),
                    None,
                )
            })
            .expect_err("the lost read refuses the merge")
            .to_string();
            assert!(
                error.contains("base policy could not be read again"),
                "{error}"
            );
            assert_eq!(
                fx.forge_lines("retry-sends"),
                vec!["run rerun 700 --failed"]
            );
            assert_eq!(
                locked(&claimed.steps).as_slice(),
                [orbit_engine::HandoffLandingStep::Stop { repairable: false }],
                "no merge intent was recorded"
            );
            let stops = locked(&claimed.stops);
            assert_eq!(
                stops[0]["waiting_gate"], "forge_observation_unavailable",
                "{}",
                stops[0]
            );
            assert!(!fx.forge.join("retry-merged").exists());
        },
    );
}

/// After an answered check rerun, losing a status, required-check, policy or
/// merge-method read to transport holds immediately behind the typed waiting
/// gate without another pass or repeated write. Once the forge recovers, the
/// owner sweep opens the next attempt, which waits on the still-running rerun
/// without asking for it a second time and then lands.
#[test]
fn a_verdict_read_lost_after_an_answered_rerun_holds_and_sweep_resumes_without_resending() {
    let cases: [(&str, ReadMatcher); 4] = [
        ("status", |op, _| op == "pr.status"),
        ("required_checks", |op, input| {
            op == "pr.required_checks" && input["policy_rest_only"] != true
        }),
        ("verdict_policy", |op, input| {
            op == "pr.required_checks" && input["policy_rest_only"] == true
        }),
        ("merge_capabilities", |op, _| op == "pr.merge_capabilities"),
    ];
    isolated(
        "ci_rerun::a_verdict_read_lost_after_an_answered_rerun_holds_and_sweep_resumes_without_resending",
        |sandbox| {
            for (label, matcher) in cases {
                in_fresh_row(sandbox, |row| {
                    let (fx, host, _) = fixture(row);
                    let claimed = claimed(&fx, &host);
                    *locked(&claimed.lose_read_after_rerun) = Some(matcher);
                    let waits = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
                    let captured = waits.clone();
                    let outcome = with_completion_clock(|| {
                        orbit_engine::test_support::with_vcs_retry_wait(
                            move |wait| captured.borrow_mut().push(wait.as_secs()),
                            || {
                                execute_deterministic_action(
                                    &claimed,
                                    "handoff_land",
                                    &json!({}),
                                    &json!({
                                        "handoff_id": "handoff-retry",
                                        "task_id": TASK_ID,
                                        "run_id": RUN_ID,
                                        "max_wait_seconds": 15,
                                        "poll_interval_seconds": 5,
                                    }),
                                    false,
                                    &HashMap::new(),
                                    None,
                                )
                            },
                        )
                    });
                    use orbit_types::workflow::DeliveryRefusal;
                    let error = outcome.expect_err("the lost read holds the landing");
                    assert!(
                        matches!(
                            error,
                            OrbitError::DeliveryRefused {
                                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                                ..
                            }
                        ),
                        "{label}: expected ForgeObservationUnavailable hold, got {error:?}"
                    );
                    assert!(
                        waits.borrow().is_empty(),
                        "{label}: holds at once without another in-run transport pass: {:?}",
                        waits.borrow()
                    );
                    assert_eq!(
                        fx.forge_lines("retry-sends"),
                        vec!["run rerun 700 --failed"],
                        "{label}: rerun was requested once"
                    );
                    assert_eq!(
                        locked(&claimed.steps).as_slice(),
                        [orbit_engine::HandoffLandingStep::Stop { repairable: false }],
                        "{label}: no merge intent was recorded"
                    );
                    {
                        let stops = locked(&claimed.stops);
                        assert_eq!(
                            stops[0]["waiting_gate"], "forge_observation_unavailable",
                            "{label}: {}",
                            stops[0]
                        );
                        assert_eq!(
                            stops[0]["observation"]["passes"], 1,
                            "{label}: single pass only: {}",
                            stops[0]
                        );
                    }
                    if label == "verdict_policy" {
                        assert!(
                            !claimed
                                .merge_method_read
                                .load(std::sync::atomic::Ordering::SeqCst),
                            "verdict_policy tripped on the verdict read before merge_capabilities"
                        );
                    }
                    assert!(!fx.forge.join("retry-merged").exists(), "{label}: no merge");

                    let gate_cleared = || {
                        use orbit_types::workflow::handoff::LandingWaitGate;
                        orbit_engine::test_support::with_vcs_retry_wait(
                            |_| {},
                            || {
                                orbit_engine::landing_wait_gate_cleared(
                                    &claimed,
                                    &claimed.context,
                                    LandingWaitGate::ForgeObservationUnavailable,
                                )
                            },
                        )
                        .unwrap()
                    };
                    assert!(
                        !gate_cleared(),
                        "{label}: gate stays closed while forge fails"
                    );

                    // Clear the network fault, and keep the rerun still running
                    // (attempt 1 failure still visible until the first poll wait)
                    // so the next attempt observes the reservation without
                    // asking for the same rerun a second time.
                    *locked(&claimed.lose_read_after_rerun) = None;
                    let applied = fx.forge.join("retry-applied");
                    if applied.exists() {
                        fs::remove_file(&applied).unwrap();
                    }
                    assert!(gate_cleared(), "{label}: owner sweep wakes next attempt");

                    locked(&claimed.steps).clear();
                    locked(&claimed.stops).clear();
                    let applied_on_wait = applied.clone();
                    let resumed = with_completion_clock(|| {
                        orbit_engine::test_support::with_vcs_retry_wait(
                            move |_| {
                                let _ = fs::write(&applied_on_wait, "2");
                            },
                            || {
                                execute_deterministic_action(
                                    &claimed,
                                    "handoff_land",
                                    &json!({}),
                                    &json!({
                                        "handoff_id": "handoff-retry",
                                        "task_id": TASK_ID,
                                        "run_id": RUN_ID,
                                        "max_wait_seconds": 15,
                                        "poll_interval_seconds": 5,
                                    }),
                                    false,
                                    &HashMap::new(),
                                    None,
                                )
                            },
                        )
                    });
                    assert_eq!(
                        resumed.unwrap_or_else(|e| panic!("{label}: {e}"))["phase"],
                        "landed",
                        "{label}"
                    );
                    assert_eq!(
                        fx.forge_lines("retry-sends"),
                        vec!["run rerun 700 --failed"],
                        "{label}: next attempt does not repeat the still-running rerun"
                    );
                    assert!(fx.forge.join("retry-merged").exists(), "{label}: landed");
                });
            }
        },
    );
}

/// When the rerun's own request fails with an unknown outcome, a subsequent
/// transport failure on a verdict read keeps the existing un-gated stop.
/// The rerun request fails with an unknown outcome, the run turns out to have
/// been rerun and passes, and the last base read before the merge is lost. No
/// merge was sent, so the pass holds without a retry.
#[test]
fn a_final_base_read_lost_after_a_failed_rerun_request_holds_behind_the_forge_gate() {
    isolated(
        "ci_rerun::a_final_base_read_lost_after_a_failed_rerun_request_holds_behind_the_forge_gate",
        |sandbox| {
            let (fx, host, _) = fixture(sandbox);
            let config_path = fx.forge.join("retry-config.json");
            let mut config: Value =
                serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
            config["reply"] = json!("unknown");
            fs::write(&config_path, serde_json::to_vec(&config).unwrap()).unwrap();

            let mut claimed = claimed(&fx, &host);
            claimed.lose_final_policy_read = true;
            let applied = fx.forge.join("retry-applied");
            let error = with_completion_clock(|| {
                orbit_engine::test_support::with_vcs_retry_wait(
                    move |_| fs::write(&applied, "2").unwrap(),
                    || {
                        execute_deterministic_action(
                            &claimed,
                            "handoff_land",
                            &json!({}),
                            &json!({"handoff_id":"handoff-retry","task_id":TASK_ID,"run_id":RUN_ID,
                                "max_wait_seconds":30,"poll_interval_seconds":5}),
                            false,
                            &HashMap::new(),
                            None,
                        )
                    },
                )
            })
            .expect_err("the lost read refuses the merge");
            assert!(
                matches!(
                    error,
                    OrbitError::DeliveryRefused {
                        refusal:
                            orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
                        ..
                    }
                ),
                "{error:?}"
            );
            assert_eq!(
                fx.forge_lines("retry-sends"),
                vec!["run rerun 700 --failed"]
            );
            assert_eq!(
                locked(&claimed.steps).as_slice(),
                [orbit_engine::HandoffLandingStep::Stop { repairable: false }],
                "one pass, and no merge intent was recorded"
            );
            let stops = locked(&claimed.stops);
            assert_eq!(
                stops[0]["waiting_gate"], "forge_observation_unavailable",
                "{}",
                stops[0]
            );
            assert!(!fx.forge.join("retry-merged").exists());
        },
    );
}

#[test]
fn a_failed_rerun_request_keeps_the_stop_without_a_waiting_gate() {
    isolated(
        "ci_rerun::a_failed_rerun_request_keeps_the_stop_without_a_waiting_gate",
        |sandbox| {
            let (fx, host, _) = fixture(sandbox);
            let config_path = fx.forge.join("retry-config.json");
            let mut config: Value =
                serde_json::from_slice(&fs::read(&config_path).unwrap()).unwrap();
            config["reply"] = json!("unknown");
            fs::write(&config_path, serde_json::to_vec(&config).unwrap()).unwrap();

            let claimed = claimed(&fx, &host);
            *locked(&claimed.lose_read_after_rerun) = Some(|op, _| op == "pr.status");
            let outcome = with_completion_clock(|| {
                execute_deterministic_action(
                    &claimed,
                    "handoff_land",
                    &json!({}),
                    &json!({"handoff_id":"handoff-retry","task_id":TASK_ID,"run_id":RUN_ID,
                        "max_wait_seconds":120,"poll_interval_seconds":5}),
                    false,
                    &HashMap::new(),
                    None,
                )
            });
            use orbit_types::workflow::DeliveryRefusal;
            let error = outcome.expect_err("failed rerun keeps the un-gated stop");
            assert!(
                !matches!(
                    error,
                    OrbitError::DeliveryRefused {
                        refusal: DeliveryRefusal::ForgeObservationUnavailable,
                        ..
                    }
                ),
                "unknown-outcome rerun must not hold behind the waiting gate: {error:?}"
            );
            assert_eq!(
                fx.forge_lines("retry-sends"),
                vec!["run rerun 700 --failed"]
            );
            assert_eq!(
                locked(&claimed.steps).as_slice(),
                [orbit_engine::HandoffLandingStep::Stop { repairable: false }]
            );
            let stops = locked(&claimed.stops);
            assert!(
                stops[0]["waiting_gate"].is_null(),
                "no waiting gate recorded after a failed write: {}",
                stops[0]
            );
            assert!(!fx.forge.join("retry-merged").exists());
        },
    );
}

#[test]
fn owner_retry_preserves_read_only_and_independent_candidate_routes() {
    isolated(
        "ci_rerun::owner_retry_preserves_read_only_and_independent_candidate_routes",
        |sandbox| {
            for case in [
                "read_only",
                "base_unproven",
                "independent",
                "policy_changed",
                "conflicting_reservation",
                "unsupported_reservation",
                "lost_applied",
                "repeat",
                "different_signature",
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host, _) = fixture(row);
                    let path = fx.forge.join("retry-config.json");
                    let mut config: Value =
                        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                    if case == "base_unproven" {
                        config["base_unproven"] = json!(true);
                        fs::write(
                            fx.forge.join("retry-log-1001"),
                            "lint\tWait\tci-await: test concluded failure\n",
                        )
                        .unwrap();
                    } else if case == "independent" {
                        config["candidate"] = json!(true);
                        fs::write(fx.forge.join("retry-log-1002"),"independent\tTests\terror: genuine candidate failure at src/feature.txt:1:1\n").unwrap();
                    } else if case == "policy_changed" {
                        fs::write(fx.forge.join("retry-change-policy"), b"change").unwrap();
                    } else if matches!(case, "conflicting_reservation" | "unsupported_reservation")
                    {
                        fs::write(
                            fx.forge.join("retry-ambiguous-ledger"),
                            if case == "unsupported_reservation" {
                                "unsupported"
                            } else {
                                "conflicting"
                            },
                        )
                        .unwrap();
                    } else if case == "lost_applied" {
                        config["reply"] = json!("lost");
                    } else if matches!(case, "repeat" | "different_signature") {
                        config["repeat"] = json!(true);
                        let root = if case == "repeat" {
                            "source failure"
                        } else {
                            "different failure"
                        };
                        fs::write(
                            fx.forge.join("retry-log-1010"),
                            format!("test\tTests\terror: {root} at src/stable:1:1\n"),
                        )
                        .unwrap();
                        fs::copy(
                            fx.forge.join("retry-log-1001"),
                            fx.forge.join("retry-log-1011"),
                        )
                        .unwrap();
                    }
                    fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
                    let mut input = fx.complete_ungated_input();
                    input["auto_fix"] = json!(case != "read_only");
                    input["completion"] = json!("review");
                    input["max_wait_seconds"] = json!(10);
                    let result = complete_with_logical_clock(&host, &input);
                    let attempts = pr_auto_fix_attempts(&host.history(TASK_ID), "42").unwrap();
                    if case == "read_only" {
                        assert!(result.is_err(), "{case}: {result:?}");
                        assert!(attempts.is_empty(), "read-only completion admits no repair");
                    } else {
                        let error = result.expect_err(case);
                        assert!(
                            orbit_types::workflow::is_pr_auto_fix_check_repair(&error.to_string()),
                            "{case}: {error}"
                        );
                        assert_eq!(
                            attempts.len(),
                            1,
                            "{case}: source failure repairs on its first observation"
                        );
                    }
                    assert!(
                        fx.forge_lines("retry-sends").is_empty(),
                        "{case}: no rerun is required before source repair"
                    );
                    assert!(
                        fx.merge_requests().is_empty(),
                        "watching never grants merge authority"
                    );
                });
            }
        },
    );
}

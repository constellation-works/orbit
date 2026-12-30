//! [ORB-14149] A provider whose selected model is at capacity, and
//! [ORB-14266] one whose content policy refused the turn, run through
//! `dispatch_v2_activity` and `execute_job_with_resume` against fake provider
//! CLIs.
//!
//! Only text the provider wrote about itself — stderr, or its own failure
//! frames on a failed exit — types the failure. The typed run skips step and
//! final recovery, so the same model is invoked once and the failure goes
//! straight to its handoff; every other failure still reaches
//! recovery and its post-recovery attempt.
//!
//! [ORB-14260] A claimed worker whose owner calls could not reach its run's
//! coordinator declares `owner_route_unavailable`; repair cannot open the
//! route either, so that run takes the same skip. [ORB-19224] So does one
//! whose required check its own sandbox refuses (`validation_route_unavailable`).

use orbit_common::OrbitError;
use orbit_common::security::child_env::allowlisted_child_env;
use orbit_engine::activity_job::{load_activity_asset, load_job_asset};
use orbit_engine::test_support::impl_test_host;
use orbit_engine::{
    DispatchError, FinalRecoveryAdmission, FinalRecoveryAdmissionRequest, JobOutcome,
    ResolvedCliExecutor, V2AuditWriter, V2DispatchInput, dispatch_v2_activity,
    execute_job_with_resume,
};
use orbit_store::Store;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::telemetry::ProviderLimitObservation;
use orbit_types::workflow::activity_job::{
    ActivityV2, ActivityV2Spec, AgentLoopSpec, DeterministicSpec, JobV2, JobV2StepBody, Provider,
    V2AuditEvent, V2AuditEventKind,
};
use orbit_types::workflow::{
    BaselineRedHold, ClaimFailureClass, PR_COMPLETION_MUTATION_STARTED_EVENT, SOURCE_REPAIR_KEY,
    SOURCE_REPAIR_RESERVED, failed_provider, is_baseline_red_failure, is_owner_route_unavailable,
    is_provider_capacity_exhausted, is_provider_failure, is_provider_limit, is_provider_refusal,
    is_provider_unavailable, is_validation_route_unavailable,
};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

const CAPACITY: &str = "Selected model is at capacity. Please try a different model.";

const CONTENT_FILTER: &str = "This content was flagged for possible cybersecurity risk. If this \
     seems wrong, try rephrasing your request. To get authorized for security work, join the \
     Trusted Access for Cyber program: https://chatgpt.com/cyber";

pub(super) const SUCCESS_ENVELOPE: &str =
    r#"{"schemaVersion":1,"status":"success","result":{},"error":null}"#;

/// A fake provider binary named for the provider it stands in for. Each
/// invocation appends a line to `invocations`.
pub(super) struct FakeProvider {
    dir: TempDir,
    pub(super) path: PathBuf,
}

impl FakeProvider {
    pub(super) fn new(
        binary: &str,
        stdout: &str,
        stderr: &str,
        exit_code: i32,
        before: &str,
    ) -> Self {
        Self::with_usage_command(binary, stdout, stderr, exit_code, before, "exit 1")
    }

    /// Keep native quota reads separate from model turns and their side effects.
    pub(super) fn with_usage_command(
        binary: &str,
        stdout: &str,
        stderr: &str,
        exit_code: i32,
        before: &str,
        usage_command: &str,
    ) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(binary);
        let invocations = dir.path().join("invocations");
        fs::write(
            &path,
            format!(
                "#!/bin/sh\ncat > /dev/null\n\
                 if [ \"$1\" = 'usage' ] && [ \"$2\" = '--json' ]; then\n{usage_command}\nexit 1\nfi\n\
                 echo invoked >> '{}'\n{before}\n\
                 cat <<'STDOUT'\n{stdout}\nSTDOUT\ncat >&2 <<'STDERR'\n{stderr}\nSTDERR\n\
                 exit {exit_code}\n",
                invocations.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        Self { dir, path }
    }

    pub(super) fn invocations(&self) -> usize {
        fs::read_to_string(self.dir.path().join("invocations"))
            .map(|text| text.lines().count())
            .unwrap_or(0)
    }
}

/// Stands in for Core: resolves the fake provider, records deterministic
/// actions, and admits final recovery so a skip is the executor's own.
pub(super) struct CapacityHost {
    cli: PathBuf,
    worktree: PathBuf,
    actions: Mutex<Vec<(String, Value)>>,
    pub(super) final_recovery_admissions: Mutex<usize>,
    /// [ORB-14695] The provider limits the runs recorded.
    pub(super) limits: Mutex<Vec<ProviderLimitObservation>>,
    /// [ORB-14696] Entries `[execution.env]` adds to the provider child's
    /// environment.
    pub(super) agent_env: Vec<(String, String)>,
    /// Provider attempts started. Each resolves its executor before its child
    /// exists, so the count does not depend on the child reaching its first line.
    provider_dispatches: Mutex<usize>,
    completion_quota_holds: Mutex<Vec<orbit_common::GithubCoreQuotaHold>>,
    /// When set, the host declines the quota record and reports this history.
    declined_quota_history: Option<Vec<TaskHistoryEntry>>,
    /// Task-history reads the host served.
    task_history_reads: Mutex<usize>,
}

impl CapacityHost {
    pub(super) fn new(cli: &Path, worktree: &Path) -> Self {
        Self {
            cli: cli.to_path_buf(),
            worktree: worktree.to_path_buf(),
            actions: Mutex::new(Vec::new()),
            final_recovery_admissions: Mutex::new(0),
            limits: Mutex::new(Vec::new()),
            agent_env: Vec::new(),
            provider_dispatches: Mutex::new(0),
            completion_quota_holds: Mutex::new(Vec::new()),
            declined_quota_history: None,
            task_history_reads: Mutex::new(0),
        }
    }

    pub(super) fn calls(&self, action: &str) -> Vec<Value> {
        self.actions
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name == action)
            .map(|(_, input)| input.clone())
            .collect()
    }

    pub(super) fn provider_dispatches(&self) -> usize {
        *self.provider_dispatches.lock().unwrap()
    }
}

impl_test_host! {
    impl Dispatch for CapacityHost {
        fn run_deterministic(
            &self,
            action: &str,
            _config: &Value,
            input: &Value,
            _tool_context: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            self.actions
                .lock()
                .unwrap()
                .push((action.to_string(), input.clone()));
            if action == "test_stub_red_base_validate" {
                let hold = BaselineRedHold {
                    base_ref: "origin/main".to_string(),
                    base_sha: "b".repeat(40),
                    command: "make ci-lint".to_string(),
                    run_id: String::new(),
                    selection: None,
                    failures: Default::default(),
                };
                return Err(DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: hold.text("required validation 'make ci-lint' fails on the base too"),
                });
            }
            if action == "test_stub_candidate_validate" {
                return Err(DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: "required validation 'make test' did not pass on candidate head"
                        .to_string(),
                });
            }
            if action == "test_stub_post_recovery_owner_route" {
                // The current call was recorded above: the first attempt is an
                // ordinary failure, the post-recovery attempt loses its owner route.
                let count = self
                    .actions
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(name, _)| name == action)
                    .count();
                if count >= 2 {
                    return Err(DispatchError::OwnerRouteUnavailable {
                        action: action.to_string(),
                        message: "the coordinator could not be reached".to_string(),
                    });
                }
                return Err(DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: "tests failed".to_string(),
                });
            }
            if action == "test_stub_post_recovery_completion_observation" {
                // The first attempt is an ordinary failure; the post-recovery
                // attempt meets a transient forge read failure.
                let count = self
                    .actions
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(name, _)| name == action)
                    .count();
                if count >= 2 {
                    return Err(DispatchError::CompletionObservationUnavailable {
                        action: action.to_string(),
                        message: "net/http: TLS handshake timeout".to_string(),
                    });
                }
                return Err(DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: "tests failed".to_string(),
                });
            }
            if action == "test_stub_unrecorded_completion_core_quota" {
                return Err(DispatchError::CompletionCoreQuota {
                    hold: orbit_common::GithubCoreQuotaHold {
                        account: "test-account".to_string(),
                        reset_epoch_seconds: 1_800_000_000,
                        fallback: None,
                    },
                    message: "the local GitHub core quota is exhausted".to_string(),
                });
            }
            if action == "test_stub_declined_fallback_completion_core_quota" {
                return Err(DispatchError::CompletionCoreQuota {
                    hold: orbit_common::GithubCoreQuotaHold {
                        account: "test-account".to_string(),
                        reset_epoch_seconds: 1_800_000_000,
                        fallback: Some(orbit_types::workflow::DeliveryRefusal::MergeQuotaUnsent),
                    },
                    message: "the local GitHub core quota is exhausted; no merge request was sent"
                        .to_string(),
                });
            }
            if action == "test_stub_delivery_refused_transport_hold" {
                return Err(DispatchError::DeliveryRefused {
                    cause: None,
                    action: action.to_string(),
                    refusal: orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
                    message: "delivery_forge_observation_unavailable: completion could not read \
                              the forge before sending a merge or auto-merge request \
                              (net/http: TLS handshake timeout); no merge or auto-merge request \
                              was sent; the task stays in review and resuming the held run reads \
                              the forge again"
                        .to_string(),
                });
            }
            if action == "test_stub_delivery_refused_graphql_hold" {
                return Err(DispatchError::DeliveryRefused {
                    cause: Some(orbit_types::workflow::HeldStepCause::CompletionQuotaObservation),
                    action: action.to_string(),
                    refusal: orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
                    message: "delivery_forge_observation_unavailable: completion could not read \
                              the forge before sending a merge or auto-merge request \
                              (gh pr view refused locally; Reads of `graphql` may resume at \
                              2027-01-15T08:00:00+00:00); no merge or auto-merge request was sent; \
                              the task stays in review and resuming the held run reads the forge \
                              again"
                        .to_string(),
                });
            }
            if action == "test_stub_post_recovery_completion_core_quota" {
                let count = self
                    .actions
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(name, _)| name == action)
                    .count();
                if count >= 2 {
                    return Err(DispatchError::CompletionCoreQuota {
                        hold: orbit_common::GithubCoreQuotaHold {
                            account: "test-account".to_string(),
                            reset_epoch_seconds: 1_800_000_000,
                            fallback: Some(
                                orbit_types::workflow::DeliveryRefusal::MergeQuotaUnsent,
                            ),
                        },
                        message: concat!(
                            "the local GitHub core quota is exhausted;",
                            " no merge request was sent"
                        )
                        .to_string(),
                    });
                }
                return Err(DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: "tests failed before recovery".to_string(),
                });
            }
            if action == "test_stub_post_recovery_non_quota" {
                let count = self
                    .actions
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(name, _)| name == action)
                    .count();
                let message = if count >= 2 {
                    "post-recovery implementation error"
                } else {
                    "tests failed before recovery"
                };
                return Err(DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: message.to_string(),
                });
            }
            Ok(match action {
                "setup" => json!({ "workspace_path": self.worktree, "base_ref": "main" }),
                _ => json!({ "action": action }),
            })
        }

        fn resolve_cli_executor(
            &self,
            _provider: &str,
        ) -> Result<ResolvedCliExecutor, DispatchError> {
            *self.provider_dispatches.lock().unwrap() += 1;
            Ok(ResolvedCliExecutor {
                command: self.cli.to_string_lossy().into_owned(),
                args: Vec::new(),
                inspection_args: None,
                image_input: None,
            })
        }
    }
}

impl_test_host! {
    impl HostEnvironment for CapacityHost {
        fn agent_subprocess_environment(
            &self,
            required_env_vars: &[&str],
        ) -> Vec<(String, String)> {
            let mut env =
                allowlisted_child_env(&orbit_common::Env::capture(), &[], required_env_vars);
            // Isolate fake Grok runs from the host's login.
            if required_env_vars.contains(&"GROK_HOME") {
                env.push((
                    "GROK_HOME".to_string(),
                    self.worktree.join("grok-home").display().to_string(),
                ));
            }
            env.extend(self.agent_env.iter().cloned());
            env
        }

        fn record_provider_limit(
            &self,
            observation: &ProviderLimitObservation,
        ) -> Result<(), OrbitError> {
            self.limits.lock().unwrap().push(observation.clone());
            Ok(())
        }
    }
}

impl_test_host! { impl RuntimeHostRunSettings for CapacityHost {} }

impl_test_host! {
    impl RunLifecycle for CapacityHost {
        fn get_task_history(&self, _task_id: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
            *self.task_history_reads.lock().unwrap() += 1;
            Ok(self.declined_quota_history.clone().unwrap_or_default())
        }
    }
}

impl_test_host! {
    impl Recovery for CapacityHost {
        fn tool_context_for_activity(
            &self,
            _run_id: Option<&str>,
            _fs_profile: Option<&str>,
            _fs_audit: Option<Arc<dyn orbit_tools::FsAuditLogger>>,
            _proc_allowed_programs: Option<&[String]>,
        ) -> orbit_tools::ToolContext {
            orbit_tools::ToolContext::default()
        }

        fn final_recovery_log_tail(&self, _run_id: &str) -> Result<Option<String>, OrbitError> {
            Ok(None)
        }

        fn admit_final_recovery(
            &self,
            _run_id: &str,
            _request: &FinalRecoveryAdmissionRequest,
        ) -> Result<FinalRecoveryAdmission, OrbitError> {
            *self.final_recovery_admissions.lock().unwrap() += 1;
            Ok(FinalRecoveryAdmission::Admitted)
        }

        fn record_completion_core_quota_hold(
            &self,
            _run_id: &str,
            _step_id: &str,
            hold: &orbit_common::GithubCoreQuotaHold,
        ) -> Result<bool, OrbitError> {
            self.completion_quota_holds
                .lock()
                .unwrap()
                .push(hold.clone());
            Ok(self.declined_quota_history.is_none())
        }
    }
}

impl_test_host! { impl ReviewGate for CapacityHost {} }

pub(super) struct JobRun {
    pub(super) outcome: Result<JobOutcome, DispatchError>,
    pub(super) events: Vec<V2AuditEvent>,
}

/// What Codex wrote when `gpt-6.1-sol` was at capacity (run
/// jrun-20261005-0456-c6): its own `error` and `turn.failed` frames after the
/// turn's tool traffic.
fn codex_capacity_frames() -> String {
    format!(
        r#"{{"type":"item.completed","item":{{"id":"item_1","type":"command_execution","command":"cargo test","aggregated_output":"","exit_code":0,"status":"completed"}}}}
{{"type":"error","message":"{CAPACITY}"}}
{{"type":"turn.failed","error":{{"message":"{CAPACITY}"}}}}"#
    )
}

/// What Codex wrote when its cybersecurity content filter ended a review of
/// sandbox code (runs jrun-20261006-0104-c24/c29): its own `error` and
/// `turn.failed` frames after the turn's tool traffic.
fn codex_content_filter_frames() -> String {
    format!(
        r#"{{"type":"item.completed","item":{{"id":"item_1","type":"command_execution","command":"rg sandbox","aggregated_output":"","exit_code":0,"status":"completed"}}}}
{{"type":"error","message":"{CONTENT_FILTER}"}}
{{"type":"turn.failed","error":{{"message":"{CONTENT_FILTER}"}}}}"#
    )
}

pub(super) fn agent_spec(provider: Provider) -> AgentLoopSpec {
    AgentLoopSpec::for_provider("implement the task".to_string(), provider, 30)
}

pub(super) fn writer(root: &Path, run_id: &str) -> Arc<V2AuditWriter> {
    let audit = root.join("audit");
    fs::create_dir_all(&audit).unwrap();
    V2AuditWriter::with_disk_sinks(
        &audit,
        Store::open_in_memory().unwrap(),
        "ws_capacity",
        run_id,
        "capacity".to_string(),
        None,
    )
    .unwrap()
}

/// Classification and host telemetry rows do not observe audit persistence.
/// Job rows keep `writer` for their durable envelope/readback assertions.
pub(super) fn outcome_writer(run_id: &str) -> Arc<V2AuditWriter> {
    Arc::new(V2AuditWriter::new(
        run_id,
        "capacity",
        Arc::new(orbit_agent::loop_engine::audit::NullSink),
    ))
}

fn deterministic_activity(name: &str) -> ActivityV2 {
    let asset = json!({
        "schemaVersion": 2,
        "kind": "Activity",
        "metadata": { "name": name },
        "spec": { "type": "deterministic", "description": name, "action": name, "config": {} },
    });
    load_activity_asset(&asset.to_string()).unwrap().spec
}

/// `setup → implement_one`, the implementation step with `step_fix` as its
/// recovery, and the job's `decide` final recovery and `handoff` failure
/// activity.
pub(super) fn implementation_job(spec: AgentLoopSpec) -> JobV2 {
    let asset = json!({
        "schemaVersion": 2,
        "kind": "Job",
        "metadata": { "name": "provider_capacity_fixture" },
        "spec": {
            "state": "enabled",
            "kind": "workflow",
            "steps": [
                {
                    "id": "setup",
                    "spec": { "type": "deterministic", "action": "setup", "config": {} }
                },
                { "id": "implement_one", "spec": ActivityV2Spec::AgentLoop(spec) },
            ],
        },
    });
    let mut job = load_job_asset(&asset.to_string()).unwrap().spec;
    job.steps[1].recovery_activity = Some("step_fix".to_string());
    job.steps[1].resolved_recovery_activity = Some(deterministic_activity("step_fix"));
    job.failure_activity = Some("handoff".to_string());
    job.resolved_failure_activity = Some(deterministic_activity("handoff"));
    job.final_recovery_activity = Some("decide".to_string());
    job.resolved_final_recovery_activity = Some(deterministic_activity("decide"));
    job
}

pub(super) fn run_job(job: &JobV2, host: &CapacityHost, run_id: &str) -> JobRun {
    run_job_with_input(
        job,
        host,
        run_id,
        json!({ "prompt": "implement", "task_ids": ["T-1"] }),
    )
}

fn run_job_with_input(job: &JobV2, host: &CapacityHost, run_id: &str, input: Value) -> JobRun {
    let audit = tempfile::tempdir().unwrap();
    let writer = writer(audit.path(), run_id);
    let outcome = execute_job_with_resume(job, input, run_id, writer.clone(), host, None);
    JobRun {
        outcome,
        events: writer.events_snapshot().unwrap(),
    }
}

fn post_recovery_completion_job(action: &str) -> JobV2 {
    let asset = json!({
        "schemaVersion": 2,
        "kind": "Job",
        "metadata": { "name": "post_recovery_completion_fixture" },
        "spec": {
            "state": "enabled",
            "kind": "workflow",
            "steps": [
                {
                    "id": "setup",
                    "spec": { "type": "deterministic", "action": "setup", "config": {} }
                },
                {
                    "id": "complete_pr",
                    "spec": { "type": "deterministic", "action": action, "config": {} }
                },
            ],
        },
    });
    let mut job = load_job_asset(&asset.to_string()).unwrap().spec;
    job.steps[1].recovery_activity = Some("step_fix".to_string());
    job.steps[1].resolved_recovery_activity = Some(deterministic_activity("step_fix"));
    job.failure_activity = Some("handoff".to_string());
    job.resolved_failure_activity = Some(deterministic_activity("handoff"));
    job
}

pub(super) fn count(events: &[V2AuditEvent], matches: impl Fn(&V2AuditEventKind) -> bool) -> usize {
    events.iter().filter(|event| matches(&event.kind)).count()
}

pub(super) fn failure_message(outcome: &Result<JobOutcome, DispatchError>) -> String {
    match outcome {
        Ok(outcome) => {
            assert!(!outcome.success, "the run must fail: {outcome:?}");
            outcome.message.clone().unwrap_or_default()
        }
        Err(error) => error.to_string(),
    }
}

/// Capacity is typed only from the provider's own failure, never from the
/// agent's transcript or an Orbit envelope, and never on a turn that finished.
fn capacity_is_typed_only_from_text_the_failed_provider_wrote() {
    let envelope_answer = format!(
        r#"{{"type":"item.completed","item":{{"type":"agent_message","text":{}}}}}"#,
        serde_json::to_string(SUCCESS_ENVELOPE).unwrap()
    );
    let cases: Vec<(&str, Provider, String, &str, i32, bool)> = vec![
        // Codex's own error and turn.failed frames on a failed exit.
        (
            "codex",
            Provider::Codex,
            codex_capacity_frames(),
            "",
            1,
            true,
        ),
        // The same text on the provider's stderr.
        ("codex", Provider::Codex, String::new(), CAPACITY, 1, true),
        // A claude error result is the provider's own frame too.
        (
            "claude",
            Provider::Claude,
            format!(r#"{{"type":"result","is_error":true,"result":"{CAPACITY}"}}"#),
            "",
            1,
            true,
        ),
        // Reported mid-turn, then the turn finished: not unavailable.
        (
            "codex",
            Provider::Codex,
            format!("{}\n{envelope_answer}", codex_capacity_frames()),
            "",
            0,
            false,
        ),
        // The agent's own answer quotes the text.
        (
            "codex",
            Provider::Codex,
            format!(
                r#"{{"type":"item.completed","item":{{"type":"agent_message","text":"{CAPACITY}"}}}}"#
            ),
            "",
            1,
            false,
        ),
        // A tool the agent ran printed it.
        (
            "codex",
            Provider::Codex,
            format!(
                r#"{{"type":"item.completed","item":{{"type":"command_execution","command":"probe","aggregated_output":"{CAPACITY}","exit_code":1,"status":"failed"}}}}"#
            ),
            "",
            1,
            false,
        ),
        // An Orbit envelope describes the work, not the provider.
        (
            "claude",
            Provider::Claude,
            format!(
                r#"{{"schemaVersion":1,"status":"failed","result":{{}},"error":{{"code":"x","message":"{CAPACITY}"}}}}"#
            ),
            "",
            1,
            false,
        ),
        // An ordinary failed exit.
        ("codex", Provider::Codex, String::new(), "boom", 1, false),
    ];
    for (index, (binary, provider, stdout, stderr, exit_code, capacity)) in
        cases.into_iter().enumerate()
    {
        let fake = FakeProvider::new(binary, &stdout, stderr, exit_code, "");
        let run_id = format!("capacity-{index}");
        let audit = tempfile::tempdir().unwrap();
        let host = CapacityHost::new(&fake.path, audit.path());
        let outcome = dispatch_v2_activity(V2DispatchInput {
            activity_name: "capacity_fixture",
            spec: &ActivityV2Spec::AgentLoop(agent_spec(provider)),
            fs_profile: None,
            input: json!({ "prompt": "implement" }),
            audit: outcome_writer(&run_id),
            run_id: &run_id,
            host: Some(&host),
        })
        .unwrap();
        let message = outcome.message.as_deref();
        assert_eq!(
            is_provider_capacity_exhausted(None, message),
            capacity,
            "case {index} ({binary} exit {exit_code}): {outcome:?}"
        );
        assert_eq!(
            is_provider_unavailable(None, message),
            capacity,
            "capacity is the only unavailability here: case {index}: {outcome:?}"
        );
        if capacity {
            assert!(!outcome.success, "case {index}: {outcome:?}");
            assert_eq!(
                message.and_then(failed_provider),
                Some(binary),
                "the failure names the provider a hold excludes: {message:?}"
            );
            assert!(
                message.is_some_and(|message| message.contains(CAPACITY)),
                "the operator sees the provider's own words: {message:?}"
            );
        }
    }
}

/// The incident run: recovery cannot change capacity and the rerun used the
/// same model. Now the provider is invoked once, neither recovery runs, and
/// the failure handoff gets the typed code.
fn a_capacity_failure_skips_recovery_and_hands_off() {
    let worktree = tempfile::tempdir().unwrap();
    let fake = FakeProvider::new("codex", &codex_capacity_frames(), "", 1, "");
    let host = CapacityHost::new(&fake.path, worktree.path());
    let run = run_job(
        &implementation_job(agent_spec(Provider::Codex)),
        &host,
        "capacity-run",
    );

    let message = failure_message(&run.outcome);
    assert!(
        is_provider_capacity_exhausted(None, Some(&message))
            && is_provider_unavailable(None, Some(&message)),
        "the run keeps the typed marker for pull-drain settlement: {message}"
    );
    assert_eq!(fake.invocations(), 1, "the same model is not rerun");
    assert!(host.calls("step_fix").is_empty(), "no step recovery runs");
    assert_eq!(
        count(&run.events, |kind| matches!(
            kind,
            V2AuditEventKind::StepRecoveryAttempted { .. }
                | V2AuditEventKind::StepPostRecoveryAttempt { .. }
        )),
        0,
        "recovery admission and the post-recovery attempt are skipped"
    );
    assert_eq!(
        *host.final_recovery_admissions.lock().unwrap(),
        0,
        "final recovery is not admitted"
    );
    assert!(host.calls("decide").is_empty());
    assert_eq!(
        count(&run.events, |kind| matches!(
            kind,
            V2AuditEventKind::FinalRecoveryAttempted { outcome, .. } if outcome == "skipped"
        )),
        1,
        "the skip is audited"
    );
    let handoff = host.calls("handoff");
    assert_eq!(handoff.len(), 1, "one failure handoff runs");
    assert_eq!(handoff[0]["failed_step_id"], "implement_one");
    assert_eq!(handoff[0]["error_code"], "provider_capacity", "{handoff:?}");
    assert!(
        handoff[0]["error_message"]
            .as_str()
            .is_some_and(|message| is_provider_capacity_exhausted(None, Some(message))),
        "{handoff:?}"
    );
}

/// [ORB-14266] A content-policy refusal is typed only from the provider's own
/// failure: Codex's content-filter frames on a failed exit, or Claude's
/// terminal result stopping for a refusal, which fails the turn even on exit
/// 0. It is a provider failure, but not an unavailability.
fn refusal_is_typed_only_from_text_the_failed_provider_wrote() {
    let envelope_answer = format!(
        r#"{{"type":"item.completed","item":{{"type":"agent_message","text":{}}}}}"#,
        serde_json::to_string(SUCCESS_ENVELOPE).unwrap()
    );
    let claude_answer = serde_json::to_string(SUCCESS_ENVELOPE).unwrap();
    let cases: Vec<(&str, Provider, String, &str, i32, bool)> = vec![
        // The incident: Codex's own content-filter frames on a failed exit.
        (
            "codex",
            Provider::Codex,
            codex_content_filter_frames(),
            "",
            1,
            true,
        ),
        // The same text on the provider's stderr.
        ("codex", Provider::Codex, String::new(), CONTENT_FILTER, 1, true),
        // Claude's terminal result stopped for a refusal: no answer stands,
        // whatever the exit code.
        (
            "claude",
            Provider::Claude,
            format!(
                r#"{{"type":"result","subtype":"success","is_error":false,"stop_reason":"refusal","result":{claude_answer}}}"#
            ),
            "",
            0,
            true,
        ),
        // Claude Code's usage-policy error result.
        (
            "claude",
            Provider::Claude,
            r#"{"type":"result","is_error":true,"result":"API Error: Claude Code is unable to respond to this request, which appears to violate our Usage Policy."}"#
                .to_string(),
            "",
            1,
            true,
        ),
        // Flagged mid-turn, then the turn finished: not a refusal.
        (
            "codex",
            Provider::Codex,
            format!("{}\n{envelope_answer}", codex_content_filter_frames()),
            "",
            0,
            false,
        ),
        // The agent's own answer quotes the filter.
        (
            "codex",
            Provider::Codex,
            format!(
                r#"{{"type":"item.completed","item":{{"type":"agent_message","text":"{CONTENT_FILTER}"}}}}"#
            ),
            "",
            1,
            false,
        ),
        // A tool the agent ran printed it.
        (
            "codex",
            Provider::Codex,
            format!(
                r#"{{"type":"item.completed","item":{{"type":"command_execution","command":"probe","aggregated_output":"{CONTENT_FILTER}","exit_code":1,"status":"failed"}}}}"#
            ),
            "",
            1,
            false,
        ),
    ];
    for (index, (binary, provider, stdout, stderr, exit_code, refusal)) in
        cases.into_iter().enumerate()
    {
        let fake = FakeProvider::new(binary, &stdout, stderr, exit_code, "");
        let run_id = format!("refusal-{index}");
        let audit = tempfile::tempdir().unwrap();
        let host = CapacityHost::new(&fake.path, audit.path());
        let outcome = dispatch_v2_activity(V2DispatchInput {
            activity_name: "refusal_fixture",
            spec: &ActivityV2Spec::AgentLoop(agent_spec(provider)),
            fs_profile: None,
            input: json!({ "prompt": "implement" }),
            audit: outcome_writer(&run_id),
            run_id: &run_id,
            host: Some(&host),
        })
        .unwrap();
        let message = outcome.message.as_deref();
        assert_eq!(
            is_provider_refusal(None, message),
            refusal,
            "case {index} ({binary} exit {exit_code}): {outcome:?}"
        );
        assert!(
            !is_provider_unavailable(None, message),
            "a refusal is not an unavailability: case {index}: {outcome:?}"
        );
        if refusal {
            assert!(!outcome.success, "case {index}: {outcome:?}");
            assert_eq!(
                message.and_then(failed_provider),
                Some(binary),
                "{message:?}"
            );
        }
    }
}

/// The incident runs: final recovery escalated a content-filter refusal it
/// could not change. Now neither recovery runs, the provider is invoked once,
/// and the failure handoff gets the typed code.
fn a_content_filter_refusal_skips_recovery_and_hands_off() {
    let worktree = tempfile::tempdir().unwrap();
    let fake = FakeProvider::new("codex", &codex_content_filter_frames(), "", 1, "");
    let host = CapacityHost::new(&fake.path, worktree.path());
    let run = run_job(
        &implementation_job(agent_spec(Provider::Codex)),
        &host,
        "refusal-run",
    );

    let message = failure_message(&run.outcome);
    assert!(
        is_provider_refusal(None, Some(&message)) && is_provider_failure(None, Some(&message)),
        "the run keeps the typed marker for run finalization: {message}"
    );
    assert_eq!(fake.invocations(), 1, "the refused task is not resent");
    assert!(host.calls("step_fix").is_empty(), "no step recovery runs");
    assert_eq!(
        *host.final_recovery_admissions.lock().unwrap(),
        0,
        "final recovery is not admitted"
    );
    assert!(host.calls("decide").is_empty(), "no final recovery runs");
    let handoff = host.calls("handoff");
    assert_eq!(handoff.len(), 1, "one failure handoff runs");
    assert_eq!(handoff[0]["error_code"], "provider_refusal", "{handoff:?}");
}

/// A declared `owner_route_unavailable` envelope is typed for the pull drain
/// and skips both recoveries; the same envelope with any other code reaches
/// step recovery (the last case of
/// `other_provider_failures_still_reach_recovery_and_the_post_recovery_attempt`).
fn a_declared_owner_route_failure_skips_recovery() {
    let worktree = tempfile::tempdir().unwrap();
    let fake = FakeProvider::new(
        "claude",
        r#"{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"owner_route_unavailable","message":"the coordinator could not be reached"}}"#,
        "",
        0,
        "",
    );
    let host = CapacityHost::new(&fake.path, worktree.path());
    let run = run_job(
        &implementation_job(agent_spec(Provider::Claude)),
        &host,
        "owner-route-run",
    );

    let message = failure_message(&run.outcome);
    let outcome = run.outcome.as_ref().expect("the run fails as an outcome");
    assert_eq!(
        outcome.failure_code,
        Some(orbit_types::workflow::StepFailureCode::OwnerRouteUnavailable),
        "the run keeps the typed code for pull-drain settlement: {message}"
    );
    assert!(
        !message.contains("[owner_route_unavailable]"),
        "no bracketed marker is stamped into new messages: {message}"
    );
    assert!(
        is_owner_route_unavailable(outcome.failure_code.as_ref(), Some(&message)),
        "the typed code classifies the run: {message}"
    );
    assert!(!is_provider_failure(None, Some(&message)), "{message}");
    assert_eq!(fake.invocations(), 1, "the step is not rerun");
    assert!(host.calls("step_fix").is_empty(), "no step recovery runs");
    assert_eq!(
        *host.final_recovery_admissions.lock().unwrap(),
        0,
        "final recovery is not admitted"
    );
    assert!(host.calls("decide").is_empty());
    assert_eq!(
        count(&run.events, |kind| matches!(
            kind,
            V2AuditEventKind::FinalRecoveryAttempted { outcome, .. } if outcome == "skipped"
        )),
        1,
        "the skip is audited"
    );
    assert_eq!(host.calls("handoff").len(), 1);
}

/// [ORB-27443] An ordinary failure reaches recovery; the post-recovery
/// attempt then meets a transient forge read failure. The typed
/// `CompletionObservationUnavailable` survives `post_recovery_attempt` with
/// both diagnostics, so the executor holds the run as
/// `ForgeObservationUnavailable` instead of failing it as `JobExecution`.
fn post_recovery_completion_observation_failures_hold() {
    let worktree = tempfile::tempdir().unwrap();
    let fake = FakeProvider::new("claude", "", "", 0, "");
    let host = CapacityHost::new(&fake.path, worktree.path());
    let mut job = implementation_job(agent_spec(Provider::Claude));
    job.final_recovery_activity = None;
    job.resolved_final_recovery_activity = None;
    let JobV2StepBody::Target(target) = &mut job.steps[1].body else {
        panic!("the deterministic fixture is a target step");
    };
    target.spec = ActivityV2Spec::Deterministic(DeterministicSpec {
        action: "test_stub_post_recovery_completion_observation".to_string(),
        config: json!({}),
    });
    let run = run_job(&job, &host, "post-recovery-completion-observation");
    let Err(error) = &run.outcome else {
        panic!("the hold is an error: {:?}", run.outcome);
    };
    let DispatchError::DeliveryRefused {
        refusal, message, ..
    } = error
    else {
        panic!("the run holds instead of failing as JobExecution: {error}");
    };
    assert_eq!(
        *refusal,
        orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable
    );
    assert!(
        message.contains("resuming the held run reads the forge again"),
        "ordinary hold keeps resume guidance: {message}"
    );
    assert!(
        message.contains("TLS handshake timeout")
            && message.contains("post-recovery attempt error")
            && message.contains("tests failed"),
        "post-recovery and original diagnostics are retained: {message}"
    );
    assert_eq!(
        host.calls("test_stub_post_recovery_completion_observation")
            .len(),
        2
    );
    assert_eq!(host.calls("step_fix").len(), 1, "step recovery ran once");
    assert!(host.calls("handoff").is_empty(), "no failure handoff runs");

    // Source-repair run hitting the same post-recovery transport hold gets
    // one-attempt guidance without mentioning a quota reset.
    let repair_host = CapacityHost::new(&fake.path, worktree.path());
    let repair_run = run_job_with_input(
        &job,
        &repair_host,
        "post-recovery-source-repair-observation",
        json!({ "prompt": "implement", "task_ids": ["T-1"], SOURCE_REPAIR_KEY: {} }),
    );
    let Err(DispatchError::DeliveryRefused {
        refusal, message, ..
    }) = &repair_run.outcome
    else {
        panic!("source-repair transport hold: {:?}", repair_run.outcome);
    };
    assert_eq!(
        *refusal,
        orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable
    );
    assert!(
        message.contains("operator source-repair authority covers one attempt only")
            && message
                .contains("`orbit job resume post-recovery-source-repair-observation` is refused")
            && message.contains("`orbit task settle-merged <task-id>`")
            && !message.contains("resuming the held run reads the forge again")
            && !message.contains("reset"),
        "source-repair transport hold must omit reset wording: {message}"
    );
}

/// `DeliveryRefused::ForgeObservationUnavailable` from `pr_complete` adapts
/// its tail for source-repair runs, strips the transient quota-reset marker on
/// both ordinary and source-repair runs, and names a reset only for quota.
fn delivery_refused_observation_holds_adapt_for_source_repair() {
    let worktree = tempfile::tempdir().unwrap();
    let fake = FakeProvider::new("claude", "", "", 0, "");
    let host = CapacityHost::new(&fake.path, worktree.path());
    for (action, expects_reset) in [
        ("test_stub_delivery_refused_transport_hold", false),
        ("test_stub_delivery_refused_graphql_hold", true),
    ] {
        for source_repair in [false, true] {
            let job = post_recovery_completion_job(action);
            let mut input = json!({ "completion": "done", "task_ids": ["T-1"] });
            if source_repair {
                input[SOURCE_REPAIR_KEY] = json!({});
            }
            let run_id = format!("{action}-{source_repair}");
            let run = run_job_with_input(&job, &host, &run_id, input);
            let Err(DispatchError::DeliveryRefused {
                cause,
                refusal,
                message,
                ..
            }) = &run.outcome
            else {
                panic!("{run_id}: expected DeliveryRefused, got {:?}", run.outcome);
            };
            assert!(
                cause.is_none(),
                "{run_id}: transient quota marker must be stripped: {cause:?}"
            );
            assert_eq!(
                *refusal,
                orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
                "{run_id}"
            );
            if source_repair {
                assert!(
                    message.contains("operator source-repair authority covers one attempt only")
                        && message.contains(&format!("`orbit job resume {run_id}` is refused"))
                        && message.contains("`orbit task settle-merged <task-id>`")
                        && !message.contains("resuming the held run reads the forge again"),
                    "{run_id}: {message}"
                );
                if expects_reset {
                    assert!(
                        message.contains("after the reset, inspect and submit"),
                        "{run_id}: {message}"
                    );
                } else {
                    assert!(
                        !message.contains("reset"),
                        "{run_id}: transport hold must not mention a quota reset: {message}"
                    );
                }
            } else {
                assert!(
                    message.contains("resuming the held run reads the forge again")
                        && !message
                            .contains("operator source-repair authority covers one attempt only"),
                    "{run_id}: {message}"
                );
            }
        }
    }
}

/// A typed local quota refusal on the post-recovery `pr_complete` attempt is
/// persisted as `MergeQuotaUnsent` and holds the run without consulting a live
/// GitHub quota source.
fn post_recovery_completion_core_quota_holds() {
    let worktree = tempfile::tempdir().unwrap();
    let fake = FakeProvider::new("claude", "", "", 0, "");
    let host = CapacityHost::new(&fake.path, worktree.path());
    let stub_action = "test_stub_post_recovery_completion_core_quota";
    let job = post_recovery_completion_job(stub_action);
    let run = run_job_with_input(
        &job,
        &host,
        "post-recovery-completion-core-quota",
        json!({ "completion": "done", "task_ids": ["T-1"] }),
    );

    let Err(DispatchError::DeliveryRefused {
        action,
        refusal,
        message,
        ..
    }) = &run.outcome
    else {
        panic!("quota refusal must hold the run: {:?}", run.outcome);
    };
    assert_eq!(action, "pr_complete");
    assert_eq!(
        *refusal,
        orbit_types::workflow::DeliveryRefusal::MergeQuotaUnsent
    );
    assert!(
        message.contains("local GitHub core quota is exhausted"),
        "{message}"
    );
    assert!(
        message.contains("original error before recovery:")
            && message.contains("tests failed before recovery"),
        "{message}"
    );
    assert_eq!(host.calls(stub_action).len(), 2);
    assert_eq!(host.calls("step_fix").len(), 1);
    assert!(
        host.calls("handoff").is_empty(),
        "a held run skips failure handoff"
    );
    let holds = host.completion_quota_holds.lock().unwrap();
    assert_eq!(holds.len(), 1, "the typed quota hold is recorded");
    assert_eq!(
        holds[0].fallback,
        Some(orbit_types::workflow::DeliveryRefusal::MergeQuotaUnsent)
    );
}

/// A quota refusal the host declines to record holds the run only when no
/// merge may have been sent and the publication is unrepaired or this run's own
/// source repair.
fn unrecorded_completion_core_quota_holds_only_unsent_publications() {
    let attempt = |operation: &str| {
        TaskHistoryEntry::new(
            chrono::Utc::now(),
            "system",
            PR_COMPLETION_MUTATION_STARTED_EVENT,
        )
        .with_note(Some(json!({ "operation": operation }).to_string()))
    };
    let reserved = TaskHistoryEntry::new(chrono::Utc::now(), "system", SOURCE_REPAIR_RESERVED);
    let ordinary = json!({ "completion": "done", "task_ids": ["T-1"] });
    let mut repair = ordinary.clone();
    repair[SOURCE_REPAIR_KEY] = json!({});
    let mut claimed = ordinary.clone();
    claimed["claimed"] = json!(true);
    for (label, input, history, holds) in [
        ("unrepaired", &ordinary, vec![], true),
        ("source repair", &repair, vec![reserved.clone()], true),
        ("merge requested", &ordinary, vec![attempt("merge")], false),
        (
            "auto-merge requested during source repair",
            &repair,
            vec![reserved, attempt("auto_merge")],
            false,
        ),
        ("rebased", &ordinary, vec![attempt("rebase")], false),
        ("claimed leaf", &claimed, vec![], false),
    ] {
        let worktree = tempfile::tempdir().unwrap();
        let fake = FakeProvider::new("claude", "", "", 0, "");
        let mut host = CapacityHost::new(&fake.path, worktree.path());
        host.declined_quota_history = Some(history);
        let job = post_recovery_completion_job("test_stub_unrecorded_completion_core_quota");
        let run = run_job_with_input(&job, &host, "unrecorded-completion-quota", input.clone());

        if holds {
            let Err(DispatchError::DeliveryRefused {
                refusal, message, ..
            }) = &run.outcome
            else {
                panic!("{label} must hold: {:?}", run.outcome);
            };
            assert_eq!(
                *refusal,
                orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
                "{label}"
            );
            assert!(
                message.contains("2027-01-15T08:00:00+00:00"),
                "{label}: {message}"
            );
            if label == "source repair" {
                assert!(
                    message.contains("operator source-repair authority covers one attempt only"),
                    "{label}: {message}"
                );
                assert!(
                    message.contains("orbit job resume unrecorded-completion-quota"),
                    "{label}: {message}"
                );
                assert!(
                    message.contains("`orbit task settle-merged <task-id>`"),
                    "{label}: {message}"
                );
                assert!(
                    !message.contains("resuming the held run reads the forge again"),
                    "{label}: {message}"
                );
            } else {
                assert!(
                    message.contains("resuming the held run reads the forge again"),
                    "{label}: {message}"
                );
                assert!(
                    !message.contains("operator source-repair authority covers one attempt only"),
                    "{label}: {message}"
                );
            }
            assert!(host.calls("handoff").is_empty(), "{label}");
        } else {
            assert!(
                !matches!(run.outcome, Err(DispatchError::DeliveryRefused { .. })),
                "{label} must stay a failure: {:?}",
                run.outcome
            );
            assert!(
                failure_message(&run.outcome).contains("core quota is exhausted"),
                "{label}: {:?}",
                run.outcome
            );
        }
    }
}

/// A declined quota hold that already carries a fallback refusal keeps that
/// refusal and its own message: the message names the reset, and the task
/// history is not read to decide anything.
fn declined_fallback_completion_core_quota_keeps_its_refusal_and_message() {
    let worktree = tempfile::tempdir().unwrap();
    let fake = FakeProvider::new("claude", "", "", 0, "");
    let mut host = CapacityHost::new(&fake.path, worktree.path());
    // Empty history: an unrepaired run with no merge provenance, which
    // `declined_quota_can_hold` would accept if it were consulted.
    host.declined_quota_history = Some(Vec::new());
    let job = post_recovery_completion_job("test_stub_declined_fallback_completion_core_quota");
    let run = run_job_with_input(
        &job,
        &host,
        "declined-fallback-completion-quota",
        json!({ "completion": "done", "task_ids": ["T-1"] }),
    );

    let Err(DispatchError::DeliveryRefused {
        action,
        refusal,
        message,
        ..
    }) = &run.outcome
    else {
        panic!(
            "declined fallback quota must hold the run: {:?}",
            run.outcome
        );
    };
    assert_eq!(action, "pr_complete");
    assert_eq!(
        *refusal,
        orbit_types::workflow::DeliveryRefusal::MergeQuotaUnsent
    );
    assert_eq!(
        message,
        "the local GitHub core quota is exhausted; no merge request was sent"
    );
    assert_eq!(
        *host.task_history_reads.lock().unwrap(),
        0,
        "a declined fallback hold does not read task history"
    );
    assert!(host.calls("handoff").is_empty());
    let holds = host.completion_quota_holds.lock().unwrap();
    assert_eq!(holds.len(), 1, "the declined hold is offered to the host");
    assert_eq!(
        holds[0].fallback,
        Some(orbit_types::workflow::DeliveryRefusal::MergeQuotaUnsent)
    );
}

/// A genuine post-recovery error remains a failed job step.
fn post_recovery_non_quota_errors_still_fail() {
    let worktree = tempfile::tempdir().unwrap();
    let fake = FakeProvider::new("claude", "", "", 0, "");
    let host = CapacityHost::new(&fake.path, worktree.path());
    let stub_action = "test_stub_post_recovery_non_quota";
    let job = post_recovery_completion_job(stub_action);
    let run = run_job_with_input(
        &job,
        &host,
        "post-recovery-non-quota-error",
        json!({ "completion": "done", "task_ids": ["T-1"] }),
    );

    let Err(DispatchError::JobExecution(message)) = &run.outcome else {
        panic!(
            "a genuine retry error must remain failed: {:?}",
            run.outcome
        );
    };
    assert!(message.contains("post-recovery attempt error"), "{message}");
    assert!(
        message.contains("post-recovery implementation error"),
        "{message}"
    );
    assert!(
        message.contains("original error before recovery:")
            && message.contains("tests failed before recovery"),
        "{message}"
    );
    assert_eq!(host.calls(stub_action).len(), 2);
    assert_eq!(host.calls("step_fix").len(), 1);
    assert_eq!(
        host.calls("handoff").len(),
        1,
        "the failure handoff still runs"
    );
    assert!(
        host.completion_quota_holds.lock().unwrap().is_empty(),
        "non-quota errors do not record quota holds"
    );
}

/// [ORB-23470] An ordinary failure reaches recovery; the post-recovery
/// attempt then loses its owner route, in either shape a step can return
/// it. Both keep `owner_route_unavailable`, skip final recovery, and keep
/// the original diagnostic, instead of collapsing to a code-less failure.
fn post_recovery_owner_route_failures_keep_their_code() {
    // Unsuccessful agent outcome carrying the typed code.
    {
        let worktree = tempfile::tempdir().unwrap();
        let counter = worktree.path().join("attempts");
        let before = format!(
            "n=$(cat '{}' 2>/dev/null || echo 0); n=$((n+1)); printf '%s' \"$n\" > '{}'; \
             if [ \"$n\" -ge 2 ]; then \
             printf '%s\\n' '{{\"schemaVersion\":1,\"status\":\"failed\",\"result\":{{}},\"error\":{{\"code\":\"owner_route_unavailable\",\"message\":\"the coordinator could not be reached\"}}}}'; \
             exit 0; fi",
            counter.display(),
            counter.display()
        );
        let fake = FakeProvider::new(
            "claude",
            r#"{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"red","message":"tests failed"}}"#,
            "",
            0,
            &before,
        );
        let host = CapacityHost::new(&fake.path, worktree.path());
        let run = run_job(
            &implementation_job(agent_spec(Provider::Claude)),
            &host,
            "post-recovery-owner-route-outcome",
        );
        let message = failure_message(&run.outcome);
        let outcome = run.outcome.as_ref().expect("the run fails as an outcome");
        assert_eq!(
            outcome.failure_code,
            Some(orbit_types::workflow::StepFailureCode::OwnerRouteUnavailable),
            "the post-recovery code is retained: {message}"
        );
        assert_eq!(
            ClaimFailureClass::of_step_failure_code(outcome.failure_code.as_ref(), Some(&message)),
            Some(ClaimFailureClass::OwnerRoute),
            "a claimed leaf classifies as owner_route, not candidate: {message}"
        );
        assert!(
            message.contains("the coordinator could not be reached")
                && message.contains("tests failed"),
            "both diagnostics are retained: {message}"
        );
        assert_eq!(
            fake.invocations(),
            2,
            "one attempt before and one after recovery"
        );
        assert_eq!(host.calls("step_fix").len(), 1, "step recovery ran once");
        assert_eq!(*host.final_recovery_admissions.lock().unwrap(), 0);
        assert!(host.calls("decide").is_empty(), "no final recovery runs");
        assert_eq!(
            count(&run.events, |kind| matches!(
                kind,
                V2AuditEventKind::FinalRecoveryAttempted { outcome, .. } if outcome == "skipped"
            )),
            1,
            "the final-recovery skip is audited"
        );
        assert_eq!(host.calls("handoff").len(), 1);
    }
    // Typed `DispatchError` from a deterministic action.
    {
        let worktree = tempfile::tempdir().unwrap();
        let fake = FakeProvider::new("claude", "", "", 0, "");
        let host = CapacityHost::new(&fake.path, worktree.path());
        let mut job = implementation_job(agent_spec(Provider::Claude));
        let JobV2StepBody::Target(target) = &mut job.steps[1].body else {
            panic!("the deterministic fixture is a target step");
        };
        target.spec = ActivityV2Spec::Deterministic(DeterministicSpec {
            action: "test_stub_post_recovery_owner_route".to_string(),
            config: json!({}),
        });
        let run = run_job(&job, &host, "post-recovery-owner-route-error");
        let Err(error) = &run.outcome else {
            panic!("the typed error is retained as an error: {:?}", run.outcome);
        };
        assert!(
            matches!(error, DispatchError::OwnerRouteUnavailable { .. }),
            "the typed variant is retained: {error}"
        );
        assert_eq!(
            error.step_failure_code(),
            Some(orbit_types::workflow::StepFailureCode::OwnerRouteUnavailable)
        );
        assert_eq!(
            ClaimFailureClass::of_step_failure_code(
                error.step_failure_code().as_ref(),
                Some(&error.to_string())
            ),
            Some(ClaimFailureClass::OwnerRoute),
            "a claimed leaf classifies as owner_route, not candidate: {error}"
        );
        assert!(
            error
                .to_string()
                .contains("the coordinator could not be reached")
                && error.to_string().contains("tests failed"),
            "both diagnostics are retained: {error}"
        );
        assert_eq!(host.calls("test_stub_post_recovery_owner_route").len(), 2);
        assert_eq!(host.calls("step_fix").len(), 1, "step recovery ran once");
        assert_eq!(*host.final_recovery_admissions.lock().unwrap(), 0);
        assert!(host.calls("decide").is_empty(), "no final recovery runs");
        assert_eq!(
            count(&run.events, |kind| matches!(
                kind,
                V2AuditEventKind::FinalRecoveryAttempted { outcome, .. } if outcome == "skipped"
            )),
            1,
            "the final-recovery skip is audited"
        );
        let handoff = host.calls("handoff");
        assert_eq!(handoff.len(), 1);
        assert_eq!(
            handoff[0]["error_code"], "owner_route_unavailable",
            "{handoff:?}"
        );
    }
}

/// [ORB-19224] A Mac worker whose `orbit plugin test` was refused because its
/// own Seatbelt profile refuses the backend's declares
/// `validation_route_unavailable`. Before the typed route that envelope
/// reached final recovery, which escalated it as human-only; now it skips both
/// recoveries, keeps the candidate as a validation-environment failure, and a
/// claimed leaf releases its claim instead of blocking the task.
fn a_declared_validation_route_failure_skips_recovery() {
    let worktree = tempfile::tempdir().unwrap();
    let fake = FakeProvider::new(
        "claude",
        r#"{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"validation_route_unavailable","message":"orbit plugin test: sandbox-exec: sandbox_apply: Operation not permitted"}}"#,
        "",
        0,
        "",
    );
    let host = CapacityHost::new(&fake.path, worktree.path());
    let run = run_job(
        &implementation_job(agent_spec(Provider::Claude)),
        &host,
        "validation-route-run",
    );

    let message = failure_message(&run.outcome);
    assert!(
        is_validation_route_unavailable(None, Some(&message)),
        "the run keeps the typed marker: {message}"
    );
    assert_eq!(
        ClaimFailureClass::of_step_failure(None, Some(&message)),
        Some(ClaimFailureClass::Environment),
        "a claimed leaf releases the claim as the lane's failure: {message}"
    );
    assert_eq!(fake.invocations(), 1, "the step is not rerun");
    assert!(host.calls("step_fix").is_empty(), "no step recovery runs");
    assert_eq!(
        *host.final_recovery_admissions.lock().unwrap(),
        0,
        "final recovery is not admitted"
    );
    assert!(host.calls("decide").is_empty(), "no final recovery runs");
    assert_eq!(
        count(&run.events, |kind| matches!(
            kind,
            V2AuditEventKind::FinalRecoveryAttempted { outcome, detail, .. }
                if outcome == "skipped"
                    && detail.as_deref().is_some_and(|detail| detail.contains("host replay"))
        )),
        1,
        "the skip is audited with the route's reason"
    );
    let handoff = host.calls("handoff");
    assert_eq!(handoff.len(), 1, "the failure handoff keeps the candidate");
    assert_eq!(
        handoff[0]["error_code"], "validation_environment",
        "{handoff:?}"
    );
}

/// Every failure that is not provider capacity still gets step recovery and
/// its post-recovery attempt: a failed exit (whose answer may even quote the
/// capacity text) and a declared `status: "failed"` envelope. A timeout takes
/// the same path; see `a_timed_out_attempt_reaches_recovery_and_the_post_recovery_attempt`.
fn other_provider_failures_still_reach_recovery_and_the_post_recovery_attempt() {
    let failed_envelope = r#"{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"red","message":"tests failed"}}"#;
    let cases: Vec<(&str, Provider, String, &str, i32)> = vec![
        ("codex", Provider::Codex, String::new(), "boom", 1),
        (
            "codex",
            Provider::Codex,
            format!(
                r#"{{"type":"item.completed","item":{{"type":"agent_message","text":"{CAPACITY}"}}}}"#
            ),
            "",
            1,
        ),
        (
            "claude",
            Provider::Claude,
            failed_envelope.to_string(),
            "",
            0,
        ),
    ];
    for (index, (binary, provider, stdout, stderr, exit_code)) in cases.into_iter().enumerate() {
        let worktree = tempfile::tempdir().unwrap();
        let fake = FakeProvider::new(binary, &stdout, stderr, exit_code, "");
        let host = CapacityHost::new(&fake.path, worktree.path());
        let mut job = implementation_job(agent_spec(provider));
        job.final_recovery_activity = None;
        job.resolved_final_recovery_activity = None;
        let run = run_job(&job, &host, &format!("recovered-{index}"));

        let message = failure_message(&run.outcome);
        assert!(
            !is_provider_unavailable(None, Some(&message)),
            "case {index}: {message}"
        );
        assert_eq!(host.calls("step_fix").len(), 1, "case {index}: {message}");
        assert_eq!(
            fake.invocations(),
            2,
            "case {index}: the post-recovery attempt reruns the step"
        );
        assert_eq!(
            count(&run.events, |kind| matches!(
                kind,
                V2AuditEventKind::StepPostRecoveryAttempt { .. }
            )),
            1,
            "case {index}"
        );
    }
}

/// A provider attempt that outlives its wall-clock budget is a failure like any
/// other: step recovery runs, and the post-recovery attempt dispatches the step
/// again. The fake sleeps ten seconds under a one-second budget, so every
/// attempt times out. The rerun is counted at dispatch, not by the fake's
/// invocation log, because a loaded host can spend the whole budget before the
/// fake writes its first line.
fn a_timed_out_attempt_reaches_recovery_and_the_post_recovery_attempt() {
    let worktree = tempfile::tempdir().unwrap();
    let fake = FakeProvider::new("claude", "", "", 0, "sleep 10");
    let host = CapacityHost::new(&fake.path, worktree.path());
    let mut spec = agent_spec(Provider::Claude);
    spec.wall_clock_timeout_seconds = 1;
    let mut job = implementation_job(spec);
    job.final_recovery_activity = None;
    job.resolved_final_recovery_activity = None;
    let run = run_job(&job, &host, "recovered-timeout");

    let message = failure_message(&run.outcome);
    assert!(
        message.contains("wall-clock timeout"),
        "the failure is the wall-clock kill, not a missing completion envelope: {message}"
    );
    assert_eq!(
        count(&run.events, |kind| matches!(
            kind,
            V2AuditEventKind::CliInvocationFinished {
                timed_out: true,
                ..
            }
        )),
        2,
        "each provider attempt is killed at the wall-clock budget: {message}"
    );
    assert!(
        !is_provider_unavailable(None, Some(&message)),
        "the timeout is a provider failure: {message}"
    );
    assert_eq!(host.calls("step_fix").len(), 1, "{message}");
    assert_eq!(
        host.provider_dispatches(),
        2,
        "the post-recovery attempt reruns the step: {message}"
    );
    assert_eq!(
        count(&run.events, |kind| matches!(
            kind,
            V2AuditEventKind::StepPostRecoveryAttempt { .. }
        )),
        1
    );
}

/// A required validation failure remains a candidate defect, so it still
/// spends step recovery and reruns validation on the repaired candidate.
fn a_required_validation_failure_still_reaches_step_recovery_and_post_recovery_attempt() {
    let worktree = tempfile::tempdir().unwrap();
    let fake = FakeProvider::new("codex", "", "", 0, "");
    let host = CapacityHost::new(&fake.path, worktree.path());
    let mut job = implementation_job(agent_spec(Provider::Codex));
    let JobV2StepBody::Target(target) = &mut job.steps[1].body else {
        panic!("the inline validation fixture is a target step");
    };
    target.spec = ActivityV2Spec::Deterministic(DeterministicSpec {
        action: "test_stub_candidate_validate".to_string(),
        config: json!({ "commands": ["make test"] }),
    });
    job.final_recovery_activity = None;
    job.resolved_final_recovery_activity = None;

    let run = run_job(&job, &host, "validation-recovery-run");
    let message = failure_message(&run.outcome);

    assert!(
        message.contains("required validation 'make test' did not pass"),
        "the validation failure remains the terminal failure: {message}"
    );
    assert_eq!(host.calls("test_stub_candidate_validate").len(), 2);
    assert_eq!(host.calls("step_fix").len(), 1);
    assert_eq!(
        count(&run.events, |kind| matches!(
            kind,
            V2AuditEventKind::StepPostRecoveryAttempt { .. }
        )),
        1,
        "validation runs once before and once after recovery"
    );
}

/// [ORB-14258] A required validation failure the base shares is not the
/// candidate's: no step or final recovery is dispatched, so the provider is
/// not invoked again, and the failure handoff receives the typed failure.
fn a_red_base_validation_failure_dispatches_no_recovery() {
    let worktree = tempfile::tempdir().unwrap();
    let answer = format!(
        r#"{{"type":"item.completed","item":{{"type":"agent_message","text":{}}}}}"#,
        serde_json::to_string(SUCCESS_ENVELOPE).unwrap()
    );
    let fake = FakeProvider::new("codex", &answer, "", 0, "");
    let host = CapacityHost::new(&fake.path, worktree.path());
    let asset = json!({
        "schemaVersion": 2,
        "kind": "Job",
        "metadata": { "name": "red_base_fixture" },
        "spec": {
            "state": "enabled",
            "kind": "workflow",
            "steps": [
                { "id": "setup", "spec": { "type": "deterministic", "action": "setup", "config": {} } },
                { "id": "implement_one", "spec": ActivityV2Spec::AgentLoop(agent_spec(Provider::Codex)) },
                { "id": "validate", "spec": { "type": "deterministic", "action": "test_stub_red_base_validate", "config": {} } },
            ],
        },
    });
    let mut job = load_job_asset(&asset.to_string()).unwrap().spec;
    job.steps[2].recovery_activity = Some("step_fix".to_string());
    job.steps[2].resolved_recovery_activity = Some(deterministic_activity("step_fix"));
    job.failure_activity = Some("handoff".to_string());
    job.resolved_failure_activity = Some(deterministic_activity("handoff"));
    job.final_recovery_activity = Some("decide".to_string());
    job.resolved_final_recovery_activity = Some(deterministic_activity("decide"));

    let run = run_job(&job, &host, "red-base-run");

    let message = failure_message(&run.outcome);
    assert!(is_baseline_red_failure(None, Some(&message)), "{message}");
    assert_eq!(
        fake.invocations(),
        1,
        "only the implementation step ran the provider"
    );
    assert_eq!(
        host.calls("test_stub_red_base_validate").len(),
        1,
        "no post-recovery attempt"
    );
    assert!(host.calls("step_fix").is_empty(), "no step recovery runs");
    assert_eq!(*host.final_recovery_admissions.lock().unwrap(), 0);
    assert!(host.calls("decide").is_empty(), "no final recovery runs");
    let handoff = host.calls("handoff");
    assert_eq!(handoff.len(), 1);
    assert_eq!(handoff[0]["failed_step_id"], "validate");
    assert_eq!(handoff[0]["error_code"], "baseline_red", "{handoff:?}");
    assert!(
        handoff[0]["error_message"]
            .as_str()
            .and_then(BaselineRedHold::from_text)
            .is_some(),
        "the handoff can read the hold: {handoff:?}"
    );
}

/// A provider failure in a later worker must survive an earlier work failure.
fn fan_out_prefers_a_provider_failure_over_an_ordinary_failure() {
    let fake = FakeProvider::new("codex", "", "", 1, "");
    fs::write(&fake.path, r#"#!/bin/sh
prompt=$(cat)
case "$prompt" in
  *later-provider-worker*)
    echo '{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"later_provider","message":"[provider_limit] provider=codex usage limit reached"}}'
    exit 0
    ;;
  *capacity-code-worker*)
    echo '{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"provider_capacity","message":"capacity reported by the typed error code"}}'
    exit 0
    ;;
  *provider-worker*)
    echo '{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"first_provider","message":"[provider_capacity] provider=codex selected model at capacity"}}'
    exit 0
    ;;
  *)
    echo '{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"work_failed","message":"ordinary work failure"}}'
    exit 0
    ;;
esac
"#).unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let host = CapacityHost::new(&fake.path, worktree.path());
    let mut spec = agent_spec(Provider::Codex);
    spec.instruction = "{{ input.label }}".into();
    for (labels, expected_code, expected_message) in [
        (
            vec![
                "ordinary-worker",
                "capacity-code-worker",
                "later-provider-worker",
            ],
            "provider_capacity",
            "capacity reported by the typed error code",
        ),
        (
            vec![
                "capacity-code-worker",
                "ordinary-worker",
                "later-provider-worker",
            ],
            "provider_capacity",
            "capacity reported by the typed error code",
        ),
        (
            vec![
                "ordinary-worker",
                "provider-worker",
                "later-provider-worker",
            ],
            "first_provider",
            "[provider_capacity] provider=codex selected model at capacity",
        ),
        (
            vec![
                "provider-worker",
                "ordinary-worker",
                "later-provider-worker",
            ],
            "first_provider",
            "[provider_capacity] provider=codex selected model at capacity",
        ),
        (
            vec![
                "later-provider-worker",
                "ordinary-worker",
                "provider-worker",
            ],
            "later_provider",
            "[provider_limit] provider=codex usage limit reached",
        ),
    ] {
        let job = load_job_asset(
            &json!({
                "schemaVersion": 2, "kind": "Job", "metadata": {"name": "fanout_failure"},
                "spec": {"state": "enabled", "kind": "workflow", "steps": [{
                    "id": "workers",
                    "fan_out": {
                        "items": serde_json::to_string(&labels).unwrap(),
                        "max_workers": 3,
                        "worker": {
                        "id": "worker", "spec": ActivityV2Spec::AgentLoop(spec.clone()),
                        "default_input": {"label": "{{ item }}"},
                        },
                    },
                    "fan_in": {"join": {"mode": "all"}, "errors": "worker_errors"},
                }]},
            })
            .to_string(),
        )
        .unwrap()
        .spec;
        let run = run_job(&job, &host, "mixed-failure");
        let message = failure_message(&run.outcome);
        let outcome = run.outcome.unwrap();
        assert!(!outcome.success);
        assert_eq!(
            outcome.failure_code.as_ref().map(|code| code.as_str()),
            Some(expected_code),
            "the selected provider diagnostic keeps its matching code: {message}"
        );
        assert!(
            message.contains(expected_message),
            "the code stays paired with its message: {message}"
        );
        match expected_code {
            "first_provider" => assert!(
                is_provider_capacity_exhausted(
                    outcome.failure_code.as_ref().map(|code| code.as_str()),
                    Some(&message),
                ),
                "the first provider failure must survive later provider failures: {message}"
            ),
            "later_provider" => assert!(
                is_provider_limit(
                    outcome.failure_code.as_ref().map(|code| code.as_str()),
                    Some(&message),
                ),
                "the first provider failure must survive later provider failures: {message}"
            ),
            "provider_capacity" => assert!(
                is_provider_capacity_exhausted(
                    outcome.failure_code.as_ref().map(|code| code.as_str()),
                    Some(&message),
                ),
                "a code-only provider failure must survive ordinary and later marked failures: {message}"
            ),
            _ => unreachable!("each scenario names a provider failure code"),
        }
        assert_eq!(
            outcome.pipeline["worker_errors"].as_array().unwrap().len(),
            labels.len()
        );
    }
}

/// A failed `parallel:` join keeps a branch's provider failure, like fan-out.
fn parallel_join_keeps_a_branch_provider_failure() {
    let fake = FakeProvider::new("codex", "", "", 1, "");
    fs::write(&fake.path, r#"#!/bin/sh
prompt=$(cat)
case "$prompt" in
  *later-provider-branch*)
    echo '{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"later_provider","message":"[provider_limit] provider=codex usage limit reached"}}'
    exit 0
    ;;
  *capacity-code-branch*)
    echo '{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"provider_capacity","message":"capacity reported by the typed error code"}}'
    exit 0
    ;;
  *provider-branch*)
    echo '{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"first_provider","message":"[provider_capacity] provider=codex selected model at capacity"}}'
    exit 0
    ;;
  *)
    echo '{"schemaVersion":1,"status":"failed","result":{},"error":{"code":"work_failed","message":"ordinary work failure"}}'
    exit 0
    ;;
esac
"#).unwrap();
    let worktree = tempfile::tempdir().unwrap();
    let host = CapacityHost::new(&fake.path, worktree.path());
    let mut spec = agent_spec(Provider::Codex);
    spec.instruction = "{{ input.label }}".into();
    for (labels, expected_code, expected_message) in [
        (
            [
                "ordinary-branch",
                "capacity-code-branch",
                "later-provider-branch",
            ],
            "provider_capacity",
            "capacity reported by the typed error code",
        ),
        (
            [
                "capacity-code-branch",
                "ordinary-branch",
                "later-provider-branch",
            ],
            "provider_capacity",
            "capacity reported by the typed error code",
        ),
        (
            [
                "ordinary-branch",
                "provider-branch",
                "later-provider-branch",
            ],
            "first_provider",
            "[provider_capacity] provider=codex selected model at capacity",
        ),
        (
            [
                "provider-branch",
                "ordinary-branch",
                "later-provider-branch",
            ],
            "first_provider",
            "[provider_capacity] provider=codex selected model at capacity",
        ),
        (
            [
                "later-provider-branch",
                "ordinary-branch",
                "provider-branch",
            ],
            "later_provider",
            "[provider_limit] provider=codex usage limit reached",
        ),
    ] {
        let branches: Vec<Value> = labels
            .iter()
            .map(|label| {
                json!({
                    "id": label,
                    "spec": ActivityV2Spec::AgentLoop(spec.clone()),
                    "default_input": {"label": label},
                })
            })
            .collect();
        let job = load_job_asset(
            &json!({
                "schemaVersion": 2, "kind": "Job", "metadata": {"name": "parallel_failure"},
                "spec": {"state": "enabled", "kind": "workflow", "steps": [{
                    "id": "branches",
                    "parallel": {"branches": branches, "join": {"mode": "all"}},
                }]},
            })
            .to_string(),
        )
        .unwrap()
        .spec;
        let run = run_job(&job, &host, "parallel-mixed-failure");
        let message = failure_message(&run.outcome);
        let outcome = run.outcome.unwrap();
        assert_eq!(
            outcome.failure_code.as_ref().map(|code| code.as_str()),
            Some(expected_code),
            "the selected provider diagnostic keeps its matching code: {message}"
        );
        assert!(
            message.contains(expected_message),
            "the code stays paired with its message: {message}"
        );
        match expected_code {
            "first_provider" => assert!(
                is_provider_capacity_exhausted(
                    outcome.failure_code.as_ref().map(|code| code.as_str()),
                    Some(&message),
                ),
                "the first provider failure must survive later provider failures: {message}"
            ),
            "later_provider" => assert!(
                is_provider_limit(
                    outcome.failure_code.as_ref().map(|code| code.as_str()),
                    Some(&message),
                ),
                "the first provider failure must survive later provider failures: {message}"
            ),
            "provider_capacity" => assert!(
                is_provider_capacity_exhausted(
                    outcome.failure_code.as_ref().map(|code| code.as_str()),
                    Some(&message),
                ),
                "a code-only provider failure must survive ordinary and later marked failures: {message}"
            ),
            _ => unreachable!("each scenario names a provider failure code"),
        }
    }
}

/// Behavior-distinct rows share one bounded family process.
#[test]
fn provider_failure_contracts_1() {
    crate::git_fixture::isolated(module_path!(), "provider_failure_contracts_1", || {
        crate::git_fixture::run_scenarios(&[
            (
                "fan_out_prefers_a_provider_failure_over_an_ordinary_failure",
                fan_out_prefers_a_provider_failure_over_an_ordinary_failure,
            ),
            (
                "parallel_join_keeps_a_branch_provider_failure",
                parallel_join_keeps_a_branch_provider_failure,
            ),
            (
                "capacity_is_typed_only_from_text_the_failed_provider_wrote",
                capacity_is_typed_only_from_text_the_failed_provider_wrote,
            ),
            (
                "a_capacity_failure_skips_recovery_and_hands_off",
                a_capacity_failure_skips_recovery_and_hands_off,
            ),
            (
                "refusal_is_typed_only_from_text_the_failed_provider_wrote",
                refusal_is_typed_only_from_text_the_failed_provider_wrote,
            ),
        ]);
    });
}

/// Behavior-distinct rows share one bounded family process.
#[test]
fn provider_failure_contracts_2() {
    crate::git_fixture::isolated(module_path!(), "provider_failure_contracts_2", || {
        crate::git_fixture::run_scenarios(&[
            (
                "a_content_filter_refusal_skips_recovery_and_hands_off",
                a_content_filter_refusal_skips_recovery_and_hands_off,
            ),
            (
                "a_declared_owner_route_failure_skips_recovery",
                a_declared_owner_route_failure_skips_recovery,
            ),
            (
                "post_recovery_owner_route_failures_keep_their_code",
                post_recovery_owner_route_failures_keep_their_code,
            ),
            (
                "post_recovery_completion_observation_failures_hold",
                post_recovery_completion_observation_failures_hold,
            ),
            (
                "delivery_refused_observation_holds_adapt_for_source_repair",
                delivery_refused_observation_holds_adapt_for_source_repair,
            ),
            (
                "post_recovery_completion_core_quota_holds",
                post_recovery_completion_core_quota_holds,
            ),
            (
                "unrecorded_completion_core_quota_holds_only_unsent_publications",
                unrecorded_completion_core_quota_holds_only_unsent_publications,
            ),
            (
                "declined_fallback_completion_core_quota_keeps_its_refusal_and_message",
                declined_fallback_completion_core_quota_keeps_its_refusal_and_message,
            ),
            (
                "post_recovery_non_quota_errors_still_fail",
                post_recovery_non_quota_errors_still_fail,
            ),
            (
                "a_declared_validation_route_failure_skips_recovery",
                a_declared_validation_route_failure_skips_recovery,
            ),
            (
                "other_provider_failures_still_reach_recovery_and_the_post_recovery_attempt",
                other_provider_failures_still_reach_recovery_and_the_post_recovery_attempt,
            ),
        ]);
    });
}

/// Behavior-distinct rows share one bounded family process.
#[test]
fn provider_failure_contracts_3() {
    crate::git_fixture::isolated(module_path!(), "provider_failure_contracts_3", || {
        crate::git_fixture::run_scenarios(&[
            (
                "a_timed_out_attempt_reaches_recovery_and_the_post_recovery_attempt",
                a_timed_out_attempt_reaches_recovery_and_the_post_recovery_attempt,
            ),
            (
                "a_required_validation_failure_still_reaches_step_recovery_and_post_recovery_attempt",
                a_required_validation_failure_still_reaches_step_recovery_and_post_recovery_attempt,
            ),
            (
                "a_red_base_validation_failure_dispatches_no_recovery",
                a_red_base_validation_failure_dispatches_no_recovery,
            ),
        ]);
    });
}

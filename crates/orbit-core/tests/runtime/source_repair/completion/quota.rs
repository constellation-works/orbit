//! A resident continues an exact reviewed PR after a host-recorded quota hold.

use orbit_common::{Env, GithubCoreQuotaHold};
use orbit_core::app::resident;
use orbit_core::app::task;
use orbit_core::runtime::JobRuns;
use orbit_engine::PluginBrokerHandle;
use orbit_store::contract::{JobRunStepParams, KeyedJobRunAdmission, TaskHistoryUpdateParams};
use orbit_types::task::{
    DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest, TaskHistoryEntry,
};
use orbit_types::workflow::{
    DeliveryRefusal, JobTargetType, PR_COMPLETION_MUTATION_STARTED_EVENT,
    PR_COMPLETION_MUTATION_UNSENT_EVENT, PrCompletionMutationUnsent, REVIEW_GATE_ARTIFACT,
    SOURCE_REPAIR_KEY, SOURCE_REPAIR_RESERVED, TASK_PR_PIPELINE_JOB, UnsentMergeCause,
};

use super::*;

#[derive(Clone, Default)]
struct Log(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Log {
    type Writer = Log;

    fn make_writer(&'a self) -> Log {
        self.clone()
    }
}

/// A published candidate whose forge answers quota probes from files, with the
/// account key the local guard records reads under.
fn quota_fixture(auto_fix: bool) -> (Fixture, PathBuf, String) {
    let (mut f, checkout) = fixture_with_auto_fix(auto_fix);
    configure_review(&mut f, &checkout);
    let calls = if auto_fix {
        super::prerequisite::prerequisite_forge(&f)
    } else {
        tail_forge(&f, "success")
    };
    // Probe answers are file-backed so the test needs no wall-clock wait.
    let root = f._root.path();
    std::fs::write(root.join("lost-read"), "").unwrap();
    std::fs::write(root.join("quota-token"), "fixture-token").unwrap();
    let gh = root.join("bin/gh");
    let script = std::fs::read_to_string(&gh).unwrap().replacen(
        "#!/bin/sh\n",
        &format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n\
             'api rate_limit') exec cat '{}';;\n 'auth token') exec cat '{}';;\nesac\n",
            root.join("capacity.json").display(),
            root.join("quota-token").display(),
        ),
        1,
    );
    std::fs::write(gh, script).unwrap();
    let env = Env::capture();
    let env = Env::from_vars(
        env.utf8_vars()
            .filter(|(name, _)| !matches!(*name, "GH_HOST" | "GH_TOKEN" | "GITHUB_TOKEN")),
    );
    f.runtime = orbit_core::test_support::with_runtime_env(f.runtime.clone(), env.clone());
    let account = orbit_tools::github_quota::inherited_account_key(&env);
    (f, calls, account)
}

/// Run the completion tail while the local guard holds an exhausted `core`
/// window for `account` that ends at `reset`.
fn throttled_tail(
    f: &Fixture,
    account: &str,
    reset: u64,
) -> Result<orbit_engine::JobOutcome, orbit_engine::DispatchError> {
    use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore};
    let store = GithubQuotaStore::new(f._root.path().join("quota-records"));
    let policy = GithubQuotaPolicy::default();
    store.record_throttle(
        &policy,
        account,
        github_quota::RESOURCE_CORE,
        &orbit_common::ProviderReadThrottle {
            reset_epoch_seconds: Some(reset),
            principal: Some("user ID 42".into()),
            ..Default::default()
        },
        reset - 600,
    );
    github_quota::with_scoped_guard(store, policy, || run_tail(f)).0
}

fn held_fixture(exercise_dispatch: bool) -> (Fixture, PathBuf) {
    let (mut f, calls, account) = quota_fixture(exercise_dispatch);
    let host = orbit_core::test_support::EngineHost::new(&f.runtime);
    let now = u64::try_from(Utc::now().timestamp()).unwrap();
    let refusal;
    if exercise_dispatch {
        let result = throttled_tail(&f, &account, now + 600);
        assert!(
            matches!(
                result,
                Err(orbit_engine::DispatchError::DeliveryRefused {
                    refusal: DeliveryRefusal::ForgeObservationUnavailable,
                    ..
                })
            ),
            "{result:?}"
        );
        refusal = DeliveryRefusal::ForgeObservationUnavailable;
    } else {
        refusal = DeliveryRefusal::MergeQuotaUnsent;
        let proof = PrCompletionMutationUnsent {
            attempt_id: "fixture-merge-attempt".into(),
            run_id: f.source.run_id.clone(),
            pr_number: "17".into(),
            cause: UnsentMergeCause::Quota {
                resource: "core".into(),
                reset_epoch_seconds: now - 30,
            },
        };
        let started_note = json!({
            "operation": "merge",
            "attempt_id": proof.attempt_id,
            "run_id": proof.run_id,
            "pr_number": proof.pr_number,
        });
        let started =
            TaskHistoryEntry::new(Utc::now(), "system", PR_COMPLETION_MUTATION_STARTED_EVENT)
                .with_note(Some(started_note.to_string()));
        let unsent =
            TaskHistoryEntry::new(Utc::now(), "system", PR_COMPLETION_MUTATION_UNSENT_EVENT)
                .with_note(Some(serde_json::to_string(&proof).unwrap()));
        f.runtime
            .stored()
            .stores()
            .task_history()
            .update_task_history(
                &f.task,
                TaskHistoryUpdateParams {
                    actor: "system".into(),
                    append_history: vec![started, unsent],
                    ..Default::default()
                },
            )
            .unwrap();
        host.completion_deadline(&f.source.run_id, "17", (now - 10) * 1000)
            .unwrap();
        assert!(
            host.record_completion_core_quota_hold(
                &f.source.run_id,
                "complete_pr",
                &GithubCoreQuotaHold {
                    account,
                    reset_epoch_seconds: now - 30,
                    fallback: Some(refusal),
                },
            )
            .unwrap(),
            "the completion host records an immutable, expired fixture hold"
        );
    }
    host.complete_job_run_step(
        &f.source.run_id,
        &JobRunStepParams {
            step_index: 10,
            target_type: JobTargetType::Job,
            target_id: TASK_PR_PIPELINE_JOB.into(),
            state: JobRunState::Held,
            started_at: Utc::now(),
            finished_at: Utc::now(),
            duration_ms: Some(1),
            exit_code: None,
            lock_wait_ms: None,
            agent_response_json: None,
            error_code: Some(refusal.error_code().into()),
            error_message: Some("GitHub core quota fixture hold".into()),
        },
    )
    .unwrap();
    f.source =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &f.source.run_id).unwrap();
    f.source.state = JobRunState::Held;
    f.source.finished_at = Some(Utc::now());
    f.source.pid = None;
    published_owner::save_run(&f, &f.source);
    (f, calls)
}

fn capacity(f: &Fixture, remaining: u64) {
    let reset = Utc::now().timestamp() + 600;
    let resource = json!({"limit":5000,"remaining":remaining,"reset":reset});
    std::fs::write(
        f._root.path().join("capacity.json"),
        json!({"resources":{"core":resource}}).to_string(),
    )
    .unwrap();
}

fn resident_call(f: &Fixture, label: &str, rights: &[&str], replay: bool) -> Result<Value, String> {
    use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
    use orbit_core::runtime::plugin::broker::{ForwardCallError, forward_call_with_status};
    use orbit_types::task::TaskArtifact;

    let workspace = f.runtime.base().workspace_id().unwrap();
    let mandate = task::add_task(
        &f.runtime,
        TaskAddParams {
            title: format!("Recover unchanged completion ({label})"),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    task::update_task_as_human(
        &f.runtime,
        &mandate,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                json!({
                    "schema": "resident.mandate/v1",
                    "goal": "Recover held completion",
                    "exit_criteria": ["The preserved pull request completes"],
                    "workspaces": [workspace],
                    "watch": {"tasks": [f.task]},
                    "crew": "fixture",
                    "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120},
                })
                .to_string(),
            )],
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .unwrap();
    crate::resident_cycle::call(
        &f.runtime,
        "orbit.resident.grant",
        json!({"task_id":mandate,"add":rights,"workspaces":[workspace]}),
        orbit_types::tool::McpCapability::Operator,
    )
    .unwrap();
    let jobs = JobRuns::shared(
        f.runtime.stored().sqlite_store().unwrap(),
        workspace.clone(),
    );
    let KeyedJobRunAdmission::Admitted(run) = jobs
        .insert_automation_job_run(
            "resident_cycle_pipeline",
            json!({"task_ids":[mandate]}),
            label,
        )
        .unwrap()
    else {
        panic!("expected a new resident cycle");
    };
    resident::begin_resident_cycle(&f.runtime, &run.run_id, Utc::now()).unwrap();
    let broker = crate::resident_cycle::resident_test_broker(&f.runtime, &mandate, &run.run_id);
    let input = json!({
        "id": f.task, "run_id": f.source.run_id, "workspace": workspace,
        "diagnosis": "Check whether the original GitHub core quota hold cleared",
    });
    let cwd = std::env::current_dir().unwrap();
    let call = || {
        forward_call_with_status(
            broker.socket_path(),
            "orbit.task.resume_delivery",
            input.clone(),
            &cwd,
            Some(&workspace),
            "mcp",
        )
        .map_err(|error| match error {
            ForwardCallError::CallerAudit(error) | ForwardCallError::BrokerAudit(error) => {
                error.to_string()
            }
        })
    };
    let result = call();
    if replay {
        let refusal = call().unwrap_err();
        assert!(refusal.contains("resident_recovery_limit"), "{refusal}");
    }
    resident::finish_resident_cycle(&f.runtime, &run.run_id).unwrap();
    result
}

pub(crate) fn resident_resumes_expired_core_hold_once() {
    let (mut f, calls) = held_fixture(false);
    let source = f.source.run_id.clone();
    let history = |fixture: &Fixture| {
        task::get_task_artifact_manifest(fixture.runtime.stored(), &fixture.task)
            .unwrap()
            .into_iter()
            .find(|entry| entry.path == REVIEW_GATE_ARTIFACT)
            .unwrap()
    };
    let original_review = history(&f);
    let prefix = orbit_core::app::run::read_run_state(f.runtime.stored(), &source)
        .unwrap()
        .unwrap();
    let original_pr = std::fs::read(&f.answer).unwrap();

    capacity(&f, 0);
    let mut changed = prefix.clone();
    changed.pipeline["validate"]["forged"] = json!(true);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &source, &changed).unwrap();
    let refusal = resident_call(&f, "edited-checkpoint", &["recover"], false).unwrap_err();
    assert!(
        refusal.contains("quota hold checkpoints changed"),
        "{refusal}"
    );
    orbit_core::app::run::write_run_state(f.runtime.stored(), &source, &prefix).unwrap();
    for (label, rights, expected) in [
        ("limited-right", &["refresh"][..], "resident_right_refused"),
        (
            "exhausted",
            &["recover"][..],
            "core quota remains exhausted",
        ),
        (
            "unverifiable",
            &["recover"][..],
            "core quota remains exhausted",
        ),
        (
            "changed-credential",
            &["recover"][..],
            "core quota remains exhausted",
        ),
        (
            "moved-head",
            &["recover"][..],
            "provider PR identity changed",
        ),
    ] {
        match label {
            "unverifiable" => std::fs::write(f._root.path().join("capacity.json"), "{}").unwrap(),
            "changed-credential" => {
                capacity(&f, 2000);
                std::fs::write(f._root.path().join("quota-token"), "another-fixture-token")
                    .unwrap();
            }
            "moved-head" => {
                std::fs::write(f._root.path().join("quota-token"), "fixture-token").unwrap();
                let mut changed: Value = serde_json::from_slice(&original_pr).unwrap();
                changed["headRefOid"] = json!(f.base);
                std::fs::write(&f.answer, changed.to_string()).unwrap();
            }
            _ => {}
        }
        let refusal = resident_call(&f, label, rights, false).unwrap_err();
        assert!(refusal.contains(expected), "{label}: {refusal}");
    }
    let jobs = JobRuns::shared(
        f.runtime.stored().sqlite_store().unwrap(),
        f.runtime.base().workspace_id().unwrap(),
    );
    let children = || {
        jobs.list_job_runs(TASK_PR_PIPELINE_JOB)
            .unwrap()
            .into_iter()
            .filter(|run| run.retry_source_run_id.as_deref() == Some(&source))
            .count()
    };
    assert_eq!(children(), 0);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );

    std::fs::write(&f.answer, original_pr).unwrap();
    let submission = resident_call(&f, "restored", &["recover"], true).unwrap();
    assert_eq!(submission["retry_source_run_id"], source);
    assert_eq!(submission["completion"], "done");
    let refusal = resident_call(&f, "another-cycle", &["recover"], false).unwrap_err();
    assert!(
        refusal.contains("quota hold already has a resumed run"),
        "{refusal}"
    );
    let run_id = submission["run_id"].as_str().unwrap();
    f.wait(run_id);
    f.start_actions(run_id);
    f.source = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), run_id).unwrap();
    let seeded = orbit_core::app::run::read_run_state(f.runtime.stored(), run_id)
        .unwrap()
        .unwrap();
    assert!(!seeded.completion_deadlines.contains_key("17"));
    for step in [
        "worktree",
        "push",
        "pr_open",
        "validate",
        "review_gate_settle",
    ] {
        assert_eq!(seeded.pipeline[step], prefix.pipeline[step], "{step}");
    }
    let (result, started) = run_tail_expect(&f, 1);
    assert!(result.unwrap().success);
    assert_eq!(started, ["complete_pr"]);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
    assert_eq!(history(&f), original_review);
    assert_eq!(children(), 1);
    let calls = std::fs::read_to_string(calls).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|line| line.contains("/pulls/17/merge"))
            .count(),
        1
    );
    assert!(!calls.lines().any(|line| line.starts_with("pr create")));
}

/// An owner drain's adoption pass at `now`, holding `--complete`.
fn drain_pass(f: &Fixture, now: chrono::DateTime<Utc>) -> Value {
    let jobs = JobRuns::shared(
        f.runtime.stored().sqlite_store().unwrap(),
        f.runtime.base().workspace_id().unwrap(),
    );
    let drain = jobs
        .insert_job_run(
            "workspace_auto_pipeline",
            1,
            Utc::now(),
            Some(json!({})),
            None,
        )
        .unwrap()
        .run_id;
    jobs.mark_job_run_running(&drain, Utc::now(), std::process::id())
        .unwrap();
    orbit_core::test_support::with_merge_quota_recovery_time(now, || {
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .run_deterministic(
                "adopt_orphaned_deliveries",
                &json!({}),
                &json!({"run_id": drain, "max_active_leaf_runs": 4, "completion": "done",
                    "auto_fix": false}),
                Default::default(),
            )
            .unwrap()["merge_quota"]
            .clone()
    })
}

/// The run the drain's recovery in `pass` resumed, made the fixture's source
/// so the tail executes it.
fn adopt_recovery(f: &mut Fixture, pass: &Value) -> String {
    let run_id = pass["started"][0]["resumed_run_id"]
        .as_str()
        .unwrap_or_else(|| panic!("{pass}"))
        .to_string();
    f.wait(&run_id);
    f.start_actions(&run_id);
    f.source = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &run_id).unwrap();
    run_id
}

fn merge_calls(calls: &std::path::Path) -> usize {
    std::fs::read_to_string(calls)
        .unwrap_or_default()
        .lines()
        .filter(|line| line.contains("/pulls/17/merge"))
        .count()
}

pub(crate) fn drain_resumes_an_unsent_merge_after_its_reset_and_lands() {
    let (mut f, calls) = held_fixture(false);
    let source = f.source.run_id.clone();
    let reset = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .iter()
        .find(|entry| entry.event == PR_COMPLETION_MUTATION_UNSENT_EVENT)
        .and_then(|entry| serde_json::from_str::<Value>(entry.note.as_deref()?).ok())
        .and_then(|proof| proof["reset_epoch_seconds"].as_i64())
        .unwrap();
    let reset_at = chrono::DateTime::from_timestamp(reset, 0).unwrap();

    let early = drain_pass(&f, reset_at - chrono::TimeDelta::seconds(1));
    assert_eq!(early["started"], json!([]), "{early}");
    assert_eq!(
        early["skipped"][0]["reason"], "quota_reset_pending",
        "{early}"
    );
    let jobs = JobRuns::shared(
        f.runtime.stored().sqlite_store().unwrap(),
        f.runtime.base().workspace_id().unwrap(),
    );
    assert!(jobs.job_run_retries(&source, 1).unwrap().is_empty());

    let pass = drain_pass(&f, Utc::now());
    assert_eq!(pass["started"][0]["source_run_id"], source, "{pass}");
    assert_eq!(pass["started"][0]["attempt"], 1, "{pass}");
    let recovery = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .into_iter()
        .find(|entry| entry.event == "pr_merge_quota_recovered")
        .unwrap();
    let record: Value = serde_json::from_str(recovery.note.as_deref().unwrap()).unwrap();
    assert_eq!(record["reset_epoch_seconds"], reset, "{record}");
    let run_id = adopt_recovery(&mut f, &pass);
    assert_eq!(record["resumed_run_id"], run_id, "{record}");
    let seeded = orbit_core::app::run::read_run_state(f.runtime.stored(), &run_id)
        .unwrap()
        .unwrap();
    assert!(!seeded.completion_deadlines.contains_key("17"));
    let (result, started) = run_tail_expect(&f, 1);
    assert!(result.unwrap().success);
    assert_eq!(started, ["complete_pr"]);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
    assert_eq!(merge_calls(&calls), 1);
    let requests = std::fs::read_to_string(&calls).unwrap();
    let merge_at = requests.find("/pulls/17/merge").unwrap();
    assert!(requests[..merge_at].contains("pr view"));
    assert!(requests[..merge_at].contains("isRequired"));
}

pub(crate) fn drain_recovery_stops_when_the_head_or_base_changes() {
    for field in ["headRefOid", "baseRefName"] {
        let (mut fixture, calls) = held_fixture(false);
        let mut moved: Value =
            serde_json::from_slice(&std::fs::read(&fixture.answer).unwrap()).unwrap();
        moved[field] = if field == "headRefOid" {
            json!(fixture.base)
        } else {
            json!("another-base")
        };
        std::fs::write(&fixture.answer, moved.to_string()).unwrap();
        let pass = drain_pass(&fixture, Utc::now());
        adopt_recovery(&mut fixture, &pass);
        let (result, _) = run_tail_expect(&fixture, 1);
        assert!(
            !matches!(&result, Ok(outcome) if outcome.success),
            "{field}: {result:?}"
        );
        assert_eq!(
            task::get_task(fixture.runtime.stored(), &fixture.task)
                .unwrap()
                .status,
            TaskStatus::Review
        );
        assert_eq!(merge_calls(&calls), 0);
    }
}

pub(crate) fn resident_quota_recovery_respects_operator_decisions() {
    let (f, _) = held_fixture(true);
    capacity(&f, 2000);
    let refusal = resident_call(&f, "before-reset", &["recover"], false).unwrap_err();
    assert!(
        refusal.contains("core quota remains exhausted"),
        "{refusal}"
    );
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let decision = DecisionRequest::new(
        f.task.clone(),
        DecisionGate::ReviewApproval,
        vec![DecisionAnswer::plain(
            "review",
            "Decide on the candidate",
            "Requires review",
        )],
        DecisionBinding::for_task(&task, None),
        "human:fixture".into(),
        Utc::now(),
    );
    f.runtime
        .stored()
        .stores()
        .task_history()
        .update_task_history(
            &f.task,
            TaskHistoryUpdateParams {
                actor: "system".into(),
                append_history: vec![decision.history_entry("system")],
                ..Default::default()
            },
        )
        .unwrap();
    let refusal = resident_call(&f, "operator-only", &["recover"], false).unwrap_err();
    assert!(
        refusal.contains("resident_recovery_decision_refused"),
        "{refusal}"
    );
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );
}

/// A quota refusal the host will not authenticate still holds an unrepaired or
/// source-repair run, names the declining guard and stores no quota record.
pub(crate) fn declined_quota_record_holds_the_run_without_a_record() {
    for guard in ["source_repair_run", "credential_not_bound"] {
        let (mut f, _, account) = quota_fixture(false);
        if guard == "source_repair_run" {
            f.source.input.as_mut().unwrap()[SOURCE_REPAIR_KEY] = json!({});
            published_owner::save_run(&f, &f.source);
            let reserved = TaskHistoryEntry::new(Utc::now(), "system", SOURCE_REPAIR_RESERVED);
            f.runtime
                .stored()
                .stores()
                .task_history()
                .update_task_history(
                    &f.task,
                    TaskHistoryUpdateParams {
                        actor: "system".into(),
                        append_history: vec![reserved],
                        ..Default::default()
                    },
                )
                .unwrap();
        } else {
            std::fs::remove_file(f._root.path().join("quota-token")).unwrap();
        }
        let reset = u64::try_from(Utc::now().timestamp()).unwrap() + 600;
        let log = Log::default();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(log.clone())
            .finish();

        let result =
            tracing::subscriber::with_default(subscriber, || throttled_tail(&f, &account, reset));

        let Err(orbit_engine::DispatchError::DeliveryRefused {
            refusal: DeliveryRefusal::ForgeObservationUnavailable,
            message,
            ..
        }) = result
        else {
            panic!("{guard}: {result:?}");
        };
        let reset = chrono::DateTime::from_timestamp(i64::try_from(reset).unwrap(), 0).unwrap();
        // GitHub's own refusal names the reset, in UTC with a `Z`.
        let reset = reset.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        assert!(message.contains(&reset), "{guard}: {message}");
        if guard == "source_repair_run" {
            assert!(
                message.contains("operator source-repair authority covers one attempt only"),
                "{guard}: {message}"
            );
            assert!(
                message.contains(&format!("orbit job resume {}", f.source.run_id)),
                "{guard}: {message}"
            );
            assert!(
                message.contains("explicit source-repair request"),
                "{guard}: {message}"
            );
            assert!(
                message.contains("`orbit task settle-merged <task-id>`"),
                "{guard}: {message}"
            );
            assert!(
                !message.contains("resuming the held run reads the forge again"),
                "{guard}: {message}"
            );
        } else {
            assert!(
                message.contains("resuming the held run reads the forge again"),
                "{guard}: {message}"
            );
            assert!(
                !message.contains("operator source-repair authority covers one attempt only"),
                "{guard}: {message}"
            );
        }
        let record = f
            .runtime
            .stored()
            .recovery_authority()
            .unwrap()
            .completion_core_quota_hold(&f.source.run_id)
            .unwrap();
        assert_eq!(record, None, "{guard}");
        let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert!(
            log.lines().any(|line| {
                line.contains("WARN")
                    && line.contains("completion quota record declined")
                    && line.contains(&format!("guard=\"{guard}\""))
            }),
            "{guard}: {log}"
        );
    }
}

/// Source-repair runs whose completion holds on a transport failure or on the
/// exhausted local `graphql` guard get one-attempt guidance, naming a reset
/// only for the quota hold. Ordinary runs keep their resume guidance.
pub(crate) fn source_repair_observation_holds_adapt_guidance() {
    use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore};

    for (kind, source_repair) in [
        ("transport", false),
        ("transport", true),
        ("graphql", false),
        ("graphql", true),
    ] {
        let (mut f, _, account) = quota_fixture(false);
        let label = format!("{kind}/source_repair={source_repair}");
        let mut history = Vec::new();
        if source_repair {
            f.source.input.as_mut().unwrap()[SOURCE_REPAIR_KEY] = json!({});
            published_owner::save_run(&f, &f.source);
            history.push(TaskHistoryEntry::new(
                Utc::now(),
                "system",
                SOURCE_REPAIR_RESERVED,
            ));
        } else if kind == "transport" {
            // Mark the publication repaired so `observation_failure` holds on
            // the first transport error rather than retrying once.
            history.push(
                TaskHistoryEntry::new(Utc::now(), "system", PR_COMPLETION_MUTATION_STARTED_EVENT)
                    .with_note(Some(json!({ "operation": "rebase" }).to_string())),
            );
        }
        if !history.is_empty() {
            f.runtime
                .stored()
                .stores()
                .task_history()
                .update_task_history(
                    &f.task,
                    TaskHistoryUpdateParams {
                        actor: "system".into(),
                        append_history: history,
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let reset = u64::try_from(Utc::now().timestamp()).unwrap() + 600;
        let result = if kind == "transport" {
            std::fs::remove_file(f._root.path().join("lost-read")).unwrap();
            run_tail(&f).0
        } else {
            let store = GithubQuotaStore::new(f._root.path().join("graphql-quota-records"));
            let policy = GithubQuotaPolicy::default();
            store.record_throttle(
                &policy,
                &account,
                github_quota::RESOURCE_GRAPHQL,
                &orbit_common::ProviderReadThrottle {
                    reset_epoch_seconds: Some(reset),
                    ..Default::default()
                },
                reset - 600,
            );
            github_quota::with_scoped_guard(store, policy, || run_tail(&f)).0
        };

        let Err(orbit_engine::DispatchError::DeliveryRefused {
            refusal: DeliveryRefusal::ForgeObservationUnavailable,
            message,
            ..
        }) = result
        else {
            panic!("{label}: {result:?}");
        };
        if source_repair {
            assert!(
                message.contains("operator source-repair authority covers one attempt only"),
                "{label}: {message}"
            );
            assert!(
                message.contains(&format!(
                    "`orbit job resume {}` is refused",
                    f.source.run_id
                )),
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
            if kind == "transport" {
                assert!(
                    !message.contains("reset"),
                    "{label}: transport hold must not mention a quota reset: {message}"
                );
            } else {
                assert!(
                    message.contains("after the reset, inspect and submit"),
                    "{label}: {message}"
                );
            }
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
    }
}

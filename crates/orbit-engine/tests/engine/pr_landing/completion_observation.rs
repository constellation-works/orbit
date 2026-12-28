//! Unsettled prerequisite observations through the public completion job.

use orbit_engine::{HostEnvironment, RunLifecycle};
use orbit_types::workflow::DeliveryRefusal;
use orbit_types::workflow::activity_job::V2AuditEventKind;
use std::cell::Cell;
use std::rc::Rc;

use super::*;

#[derive(Default)]
pub(super) struct ReaderProbe {
    /// How often the host was asked for its pull request reader.
    pub(super) pr_binds: Mutex<usize>,
    observe_calls: Mutex<usize>,
    read_calls: Mutex<usize>,
    pub(super) private_ops: Mutex<Vec<String>>,
    private_inputs: Mutex<Vec<(String, Value)>>,
}

struct ObserveOnlyReader<'a> {
    inner: &'a DeliveryHost,
    probe: &'a ReaderProbe,
}

impl orbit_engine::pr::Reader for ObserveOnlyReader<'_> {
    fn observe(
        &self,
        query: orbit_engine::pr::StatusQuery<'_>,
    ) -> Result<orbit_engine::pr::StatusAnswer, OrbitError> {
        *self.probe.observe_calls.lock().unwrap() += 1;
        let (operation, input) = query.into_operation();
        self.inner
            .run_private_vcs_operation(operation, input)
            .map(orbit_engine::pr::StatusAnswer::from_response)
    }
}

struct FailingBoundReader<'a> {
    inner: &'a DeliveryHost,
    probe: &'a ReaderProbe,
    message: &'static str,
}

impl orbit_engine::pr::Reader for FailingBoundReader<'_> {
    fn observe(
        &self,
        query: orbit_engine::pr::StatusQuery<'_>,
    ) -> Result<orbit_engine::pr::StatusAnswer, OrbitError> {
        *self.probe.observe_calls.lock().unwrap() += 1;
        let (operation, input) = query.into_operation();
        self.inner
            .run_private_vcs_operation(operation, input)
            .map(orbit_engine::pr::StatusAnswer::from_response)
    }

    fn read(&self, _query: orbit_engine::pr::Query<'_>) -> Result<Value, OrbitError> {
        *self.probe.read_calls.lock().unwrap() += 1;
        Err(OrbitError::Execution(self.message.into()))
    }
}

pub(super) struct CustomPrReaderHost<'a> {
    pub(super) inner: &'a DeliveryHost,
    pub(super) reader: &'a dyn orbit_engine::pr::Reader,
    /// `None` leaves Git reads to the engine's own reader.
    pub(super) git: Option<&'a dyn orbit_engine::git::Reader>,
    pub(super) probe: &'a ReaderProbe,
    pub(super) deny_mutations: bool,
}

orbit_engine::test_support::impl_test_host! {
    impl Dispatch for CustomPrReaderHost<'_> {
        fn run_deterministic(
            &self,
            action: &str,
            config: &Value,
            input: &Value,
            _tool_context: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            execute_deterministic_action(self, action, config, input, false, &HashMap::new(), None)
                .map_err(|error| DispatchError::DeterministicActionFailed {
                    action: action.to_string(),
                    message: error.to_string(),
                })
        }
    }
}

orbit_engine::test_support::impl_test_host! {
    impl HostEnvironment for CustomPrReaderHost<'_> {
        fn git_reader(&self) -> Option<&dyn orbit_engine::git::Reader> {
            self.git
        }

        fn pr_reader(&self) -> Option<&dyn orbit_engine::pr::Reader> {
            *self.probe.pr_binds.lock().unwrap() += 1;
            Some(self.reader)
        }

        fn hosted_bubblewrap_tests(
            &self,
            repo: &std::path::Path,
            number: u64,
            head: &str,
            final_pass: bool,
        ) -> Res<Option<orbit_types::workflow::ObservedEvidence>> {
            self.inner
                .hosted_bubblewrap_tests(repo, number, head, final_pass)
        }

        fn pr_publisher(
            &self,
        ) -> orbit_engine::pr::Binding<'_, dyn orbit_engine::pr::Publisher + '_> {
            if self.deny_mutations {
                orbit_engine::pr::Binding::Unavailable
            } else {
                orbit_engine::pr::Binding::Private
            }
        }

        fn pr_merger(&self) -> orbit_engine::pr::Binding<'_, dyn orbit_engine::pr::Merger + '_> {
            if self.deny_mutations {
                orbit_engine::pr::Binding::Unavailable
            } else {
                orbit_engine::pr::Binding::Private
            }
        }

        fn run_private_vcs_operation(&self, operation: &str, input: Value) -> Res<Value> {
            self.probe.private_ops.lock().unwrap().push(operation.to_string());
            self.probe
                .private_inputs
                .lock()
                .unwrap()
                .push((operation.to_string(), input.clone()));
            self.inner.run_private_vcs_operation(operation, input)
        }
    }
}

orbit_engine::test_support::impl_test_host! {
    impl RuntimeHostRunSettings for CustomPrReaderHost<'_> {
        fn run_settings(&self) -> std::sync::Arc<orbit_engine::RunSettings> {
            orbit_engine::RuntimeHostRunSettings::run_settings(self.inner)
        }
    }
}

orbit_engine::test_support::impl_test_host! {
    impl RunLifecycle for CustomPrReaderHost<'_> {
        fn get_job_run(&self, run_id: &str) -> Res<Option<orbit_types::workflow::JobRun>> {
            RunLifecycle::get_job_run(self.inner, run_id)
        }

        fn read_run_state(&self, run_id: &str) -> Res<Option<PipelineState>> {
            RunLifecycle::read_run_state(self.inner, run_id)
        }

        fn get_task(&self, task_id: &str) -> Res<orbit_types::task::Task> {
            RunLifecycle::get_task(self.inner, task_id)
        }

        fn list_tasks_filtered(
            &self,
            status: Option<TaskStatus>,
            priority: Option<orbit_types::task::TaskPriority>,
            parent_id: Option<&str>,
            job_run_id: Option<&str>,
            external_ref: Option<&ExternalRef>,
            has_external_ref_system: Option<&str>,
        ) -> Res<Vec<orbit_types::task::Task>> {
            RunLifecycle::list_tasks_filtered(
                self.inner,
                status,
                priority,
                parent_id,
                job_run_id,
                external_ref,
                has_external_ref_system,
            )
        }

        fn get_task_comments(&self, task_id: &str) -> Res<Vec<TaskComment>> {
            RunLifecycle::get_task_comments(self.inner, task_id)
        }

        fn get_task_history(&self, task_id: &str) -> Res<Vec<TaskHistoryEntry>> {
            RunLifecycle::get_task_history(self.inner, task_id)
        }

        fn update_task_from_activity(
            &self,
            task_id: &str,
            update: orbit_engine::TaskActivityUpdate,
        ) -> Res<orbit_types::task::Task> {
            RunLifecycle::update_task_from_activity(self.inner, task_id, update)
        }

        fn apply_task_automation_update(
            &self,
            task_id: &str,
            update: TaskAutomationUpdate,
        ) -> Res<()> {
            RunLifecycle::apply_task_automation_update(self.inner, task_id, update)
        }
    }
}

orbit_engine::test_support::impl_test_host! {
    impl Recovery for CustomPrReaderHost<'_> {}
}

orbit_engine::test_support::impl_test_host! {
    impl ReviewGate for CustomPrReaderHost<'_> {
        fn record_review_landing(&self, request: &orbit_engine::ReviewLandingRequest) -> Res<()> {
            ReviewGate::record_review_landing(self.inner, request)
        }

        fn release_review_attempt(&self, request: &orbit_engine::ReviewReleaseRequest) -> Res<()> {
            ReviewGate::release_review_attempt(self.inner, request)
        }
    }
}

#[test]
fn unreadable_prerequisite_retries_until_green_or_the_original_deadline() {
    isolated(
        "completion_observation::unreadable_prerequisite_retries_until_green_or_the_original_deadline",
        |sandbox| {
            for persistent in [false, true] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = accepted_landing::setup(row, accepted_landing::NEW);
                    // The first required check is pending. Once it settles, a
                    // malformed prerequisite observation interrupts the next poll.
                    fs::write(fx.forge.join("pending-before-emission"), "pending").unwrap();
                    fs::write(fx.forge.join("unreadable-integration"), "2").unwrap();
                    if persistent {
                        fs::write(fx.forge.join("integration-repeat"), "repeat").unwrap();
                    }
                    let mut input = fx.complete_input();
                    input["auto_fix"] = json!(true);
                    host.script("test_checkpoint", json!({"workspace_path":fx.repo}));
                    host.script(
                        "test_final_decision",
                        json!({"decision":"escalate",
                        "diagnosis":"unexpected recovery", "human_action":"inspect"}),
                    );
                    let mut job = job_asset(json!([
                        {"id":"setup","target":"activity:checkpoint"},
                        {"id":"complete_pr","target":"activity:pr_complete","default_input":input}
                    ]));
                    // Leave recovery disabled for the persistent case so the
                    // original completion error is directly observable.
                    if !persistent {
                        job.final_recovery_activity = Some("decide".into());
                    }
                    let mut catalog = V2ActivityCatalog::new();
                    for (name, action) in [
                        ("checkpoint", "test_checkpoint"),
                        ("pr_complete", "pr_complete"),
                        ("decide", "test_final_decision"),
                    ] {
                        catalog.insert(
                            name,
                            super::auto_fix::pr_landing_fixture_activity(name, action),
                        );
                    }
                    resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
                    let (writer, _, _) = build_writer_and_sinks(&row.join("audit"), RUN_ID);
                    let clock = Rc::new(Cell::new(1_000_000_u64));
                    let now = Rc::clone(&clock);
                    let waited = Rc::clone(&clock);
                    let forge = fx.forge.clone();
                    let result = orbit_engine::test_support::with_prerequisite_clock(
                        move || now.get(),
                        |_, _| {},
                        || {
                            orbit_engine::test_support::with_vcs_retry_wait(
                                move |duration| {
                                    waited.set(
                                        waited.get() + u64::try_from(duration.as_millis()).unwrap(),
                                    );
                                    if forge.join("pending-before-emission").exists() {
                                        fs::remove_file(forge.join("pending-before-emission"))
                                            .unwrap();
                                    }
                                },
                                || {
                                    execute_job_with_resume(
                                        &job,
                                        json!({"task_ids":[TASK_ID]}),
                                        RUN_ID,
                                        writer.clone(),
                                        &host,
                                        None,
                                    )
                                },
                            )
                        },
                    );
                    assert!(fx.forge.join("integration-hit").exists());
                    let reads: usize = fx
                        .forge_state("integration-reads")
                        .unwrap()
                        .parse()
                        .unwrap();
                    assert!(
                        reads >= 2,
                        "unreadable evidence must be retried: {result:?}"
                    );
                    if persistent {
                        let error = result.unwrap_err().to_string();
                        assert!(
                            error.contains(
                                "workflow prerequisite evidence is unavailable (invalid API JSON)"
                            ),
                            "{error}"
                        );
                        assert_eq!(
                            clock.get(),
                            1_030_000,
                            "retries spend the original deadline"
                        );
                        assert!(!fx.forge.join("mutations").exists());
                        assert_eq!(host.status(TASK_ID), TaskStatus::Review);
                    } else {
                        assert!(result.unwrap().success);
                        assert_eq!(host.status(TASK_ID), TaskStatus::Done);
                        assert_eq!(
                            fs::read_to_string(fx.forge.join("mutations")).unwrap(),
                            "update\nmerge\n"
                        );
                        assert!(
                            !writer
                                .events_snapshot()
                                .unwrap()
                                .iter()
                                .any(|event| matches!(
                                    event.kind,
                                    V2AuditEventKind::FinalRecoveryAttempted { .. }
                                ))
                        );
                    }
                });
            }
        },
    );
}

fn seed_completion_mutation(host: &DeliveryHost, operation: &str, head_sha: &str) {
    host.apply_task_automation_update(
        TASK_ID,
        TaskAutomationUpdate {
            append_history: vec![
                TaskHistoryEntry::new(
                    Utc::now(),
                    "system",
                    orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT,
                )
                .with_note(Some(
                    json!({
                        "run_id": RUN_ID,
                        "operation": operation,
                        "pr_number": PR_NUMBER,
                        "head_sha": head_sha,
                    })
                    .to_string(),
                )),
            ],
            ..Default::default()
        },
    )
    .unwrap();
}

#[test]
fn post_rebase_transient_pr_status_and_capabilities_hold() {
    const TLS: &str = "Post \"https://api.github.com/graphql\": net/http: TLS handshake timeout";
    const UNAUTHORIZED: &str = "HTTP 401: Bad credentials (https://api.github.com/graphql)";
    isolated(
        "completion_observation::post_rebase_transient_pr_status_and_capabilities_hold",
        |sandbox| {
            // 1. Prior local `operation: "rebase"` or `operation: "base_refresh_merge"`
            //    + transient PR_STATUS failure -> held.
            for operation in ["rebase", "base_refresh_merge"] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = fx_host(row);
                    open_for_completion(&fx, &host);
                    seed_completion_mutation(&host, operation, &fx.candidate);
                    fx.script_status_failures(10, TLS);
                    host.script(
                        "test_final_decision",
                        json!({"decision":"escalate",
                    "diagnosis":"unexpected recovery", "human_action":"inspect"}),
                    );
                    host.script("test_failure_handoff", json!({"unexpected": true}));
                    let mut job = job_asset(json!([
                        {
                            "id": "complete_pr",
                            "target": "activity:pr_complete",
                            "default_input": fx.complete_input()
                        }
                    ]));
                    job.failure_activity = Some("failure_handoff".into());
                    job.final_recovery_activity = Some("decide".into());
                    let mut catalog = V2ActivityCatalog::new();
                    for (name, action) in [
                        ("pr_complete", "pr_complete"),
                        ("failure_handoff", "test_failure_handoff"),
                        ("decide", "test_final_decision"),
                    ] {
                        catalog.insert(
                            name,
                            super::auto_fix::pr_landing_fixture_activity(name, action),
                        );
                    }
                    resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
                    let (writer, _, _) = build_writer_and_sinks(&row.join("audit"), RUN_ID);
                    let result = with_completion_clock(|| {
                        execute_job_with_resume(
                            &job,
                            json!({"task_ids":[TASK_ID]}),
                            RUN_ID,
                            writer,
                            &host,
                            None,
                        )
                    });
                    let err = result.unwrap_err();
                    assert!(
                        matches!(
                            &err,
                            DispatchError::DeliveryRefused {
                                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                                message,
                                ..
                            } if message.contains("TLS handshake timeout")
                                && message.contains("no merge or auto-merge request was sent")
                        ),
                        "post-rebase PR_STATUS TLS error must hold as ForgeObservationUnavailable: {err}"
                    );
                    assert_eq!(host.status(TASK_ID), TaskStatus::Review);
                    assert_eq!(fx.head(), fx.candidate);
                    assert!(fx.merge_requests().is_empty());
                    assert!(host.landings().is_empty());
                    assert!(host.failure_checkpoints().is_empty());
                });
            }

            // 2. Post-recovery `pr_complete` after `git_rebase` conflict + transient PR_STATUS -> held.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = fx_host(row);
                open_for_completion(&fx, &host);
                fx.commit_on_base(FEATURE, "base change\n");
                fx.script_checks(&["dirty"]);
                fx.script_pr_views(&["success", TLS]);
                host.script("test_conflict_recovery", json!({"resolved": true}));
                host.script(
                    "test_final_decision",
                    json!({"decision":"escalate",
                    "diagnosis":"unexpected recovery", "human_action":"inspect"}),
                );
                let mut input = fx.complete_ungated_input();
                input["completion"] = json!("done");
                let mut job = job_asset(json!([{
                    "id": "complete_pr",
                    "target": "activity:pr_complete",
                    "recovery_activity": "pr_conflict_recovery",
                    "default_input": input,
                }]));
                job.final_recovery_activity = Some("decide".into());
                let mut catalog = V2ActivityCatalog::new();
                for (name, action) in [
                    ("pr_complete", "pr_complete"),
                    ("pr_conflict_recovery", "test_conflict_recovery"),
                    ("decide", "test_final_decision"),
                ] {
                    catalog.insert(
                        name,
                        super::auto_fix::pr_landing_fixture_activity(name, action),
                    );
                }
                resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
                let (writer, _, _) = build_writer_and_sinks(&row.join("audit"), RUN_ID);
                let result = with_completion_clock(|| {
                    execute_job_with_resume(
                        &job,
                        json!({"task_ids":[TASK_ID]}),
                        RUN_ID,
                        writer,
                        &host,
                        None,
                    )
                });
                let err = result.unwrap_err();
                assert!(
                    host.history(TASK_ID).iter().any(|entry| {
                        entry.event == orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT
                            && entry
                                .note
                                .as_deref()
                                .is_some_and(|note| note.contains("\"rebase\""))
                    }),
                    "rebase mutation provenance must be recorded"
                );
                assert!(
                    matches!(
                        &err,
                        DispatchError::DeliveryRefused {
                            refusal: orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
                            message,
                            ..
                        } if message.contains("TLS handshake timeout")
                            && message.contains("original error before recovery:")
                    ),
                    "post-recovery PR_STATUS TLS error after rebase conflict must hold: {err}"
                );
                assert_eq!(host.status(TASK_ID), TaskStatus::Review);
                assert!(fx.merge_requests().is_empty());
                assert!(host.landings().is_empty());
                assert!(host.failure_checkpoints().is_empty());
            });

            // 3. Prior `operation: "rebase"` + transient `resolved_capabilities` failure -> held.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = accepted_landing::setup(row, accepted_landing::NEW);
                fs::write(fx.forge.join("base-applied"), "current").unwrap();
                fs::write(fx.forge.join("fault-match"), "autoMergeAllowed").unwrap();
                fs::write(fx.forge.join("fault-stderr"), TLS).unwrap();
                fs::write(fx.forge.join("fault-repeat"), "repeat").unwrap();
                seed_completion_mutation(&host, "rebase", &fx.candidate);
                let mut job = job_asset(json!([
                    {"id":"complete_pr","target":"activity:pr_complete","default_input":fx.complete_input()}
                ]));
                job.final_recovery_activity = Some("decide".into());
                let mut catalog = V2ActivityCatalog::new();
                for (name, action) in [
                    ("pr_complete", "pr_complete"),
                    ("decide", "test_final_decision"),
                ] {
                    catalog.insert(
                        name,
                        super::auto_fix::pr_landing_fixture_activity(name, action),
                    );
                }
                resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
                let (writer, _, _) = build_writer_and_sinks(&row.join("audit"), RUN_ID);
                let result = with_completion_clock(|| {
                    execute_job_with_resume(
                        &job,
                        json!({"task_ids":[TASK_ID]}),
                        RUN_ID,
                        writer,
                        &host,
                        None,
                    )
                });
                let err = result.unwrap_err();
                assert!(
                    matches!(
                        &err,
                        DispatchError::DeliveryRefused {
                            refusal: orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
                            message,
                            ..
                        } if message.contains("TLS handshake timeout")
                    ),
                    "post-rebase resolved_capabilities TLS error must hold: {err}"
                );
                assert_eq!(host.status(TASK_ID), TaskStatus::Review);
                assert_eq!(fx.head(), fx.candidate);
                assert!(!fx.forge.join("mutations").exists());
                assert!(host.landings().is_empty());
            });

            // 4. In-invocation conflict refresh (rebase + push) followed by transient PR_STATUS -> held.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = fx_host(row);
                open_for_completion(&fx, &host);
                fx.advance_base();
                fx.script_checks(&["dirty", "success"]);
                fx.script_pr_views(&["success", TLS]);
                let mut input = fx.complete_ungated_input();
                input["completion"] = json!("done");
                let err = complete_with_logical_clock(&host, &input).unwrap_err();
                assert!(
                    matches!(
                        &err,
                        OrbitError::DeliveryRefused {
                            refusal: orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable,
                            message,
                            ..
                        } if message.contains("TLS handshake timeout")
                    ),
                    "in-invocation conflict refresh followed by TLS error must hold: {err}"
                );
                assert_eq!(host.status(TASK_ID), TaskStatus::Review);
                assert!(fx.merge_requests().is_empty());
                assert!(host.landings().is_empty());
            });

            // 5. Genuine merge mutation (`operation: "merge"`), ambiguous merge reconciliation,
            //    and non-transient errors remain unchanged.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = fx_host(row);
                open_for_completion(&fx, &host);
                seed_completion_mutation(&host, "merge", &fx.candidate);
                fx.script_status_failures(10, TLS);
                let err = complete_with_logical_clock(&host, &fx.complete_input()).unwrap_err();
                assert!(
                    !matches!(err, OrbitError::DeliveryRefused { .. }),
                    "genuine merge mutation must not become DeliveryRefused: {err}"
                );
                assert!(err.to_string().contains("TLS handshake timeout"), "{err}");
            });
            in_fresh_row(sandbox, |row| {
                let (fx, host) = fx_host(row);
                open_for_completion(&fx, &host);
                seed_completion_mutation(&host, "rebase", &fx.candidate);
                fx.script_status_failures(10, UNAUTHORIZED);
                let err = complete_with_logical_clock(&host, &fx.complete_input()).unwrap_err();
                assert!(
                    !matches!(err, OrbitError::DeliveryRefused { .. }),
                    "non-transient error after rebase must stay a failure: {err}"
                );
                assert!(err.to_string().contains("Bad credentials"), "{err}");
            });
            in_fresh_row(sandbox, |row| {
                let (fx, host) = fx_host(row);
                open_for_completion(&fx, &host);
                seed_completion_mutation(&host, "rebase", &fx.candidate);
                fx.script_merges(&["server_error+merged"]);
                let completed = complete_with_logical_clock(&host, &fx.complete_input()).unwrap();
                assert_eq!(completed["merge"]["merged"], true);
                assert_eq!(host.status(TASK_ID), TaskStatus::Done);
            });
        },
    );
}

#[test]
fn exhausted_core_after_repair_holds_without_recovery() {
    use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore};
    isolated(
        "completion_observation::exhausted_core_after_repair_holds_without_recovery",
        |sandbox| {
            for operation in ["rebase", "base_refresh_merge", "merge", "auto_merge"] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = fx_host(row);
                    open_for_completion(&fx, &host);
                    seed_completion_mutation(&host, operation, &fx.candidate);
                    let now = u64::try_from(Utc::now().timestamp()).unwrap();
                    let reset = now + 300;
                    fs::write(
                        fx.forge.join("merge-quota-limit"),
                        json!({"resources": {
                            "core": {"limit": 5000, "remaining": 0, "reset": reset},
                            "graphql": {"limit": 5000, "remaining": 4000, "reset": reset}
                        }})
                        .to_string(),
                    )
                    .unwrap();
                    let store = GithubQuotaStore::new(fx.forge.join("quota-held"));
                    let account =
                        github_quota::inherited_account_key(&orbit_common::Env::capture());
                    store.record_throttle(
                        &GithubQuotaPolicy::default(),
                        &account,
                        github_quota::RESOURCE_CORE,
                        &orbit_common::ProviderReadThrottle {
                            reset_epoch_seconds: Some(reset),
                            ..Default::default()
                        },
                        now,
                    );
                    let mut job = job_asset(json!([{
                        "id": "complete_pr",
                        "target": "activity:pr_complete",
                        "default_input": fx.complete_input(),
                    }]));
                    job.final_recovery_activity = Some("decide".into());
                    let mut catalog = V2ActivityCatalog::new();
                    for (name, action) in [
                        ("pr_complete", "pr_complete"),
                        ("decide", "test_final_decision"),
                    ] {
                        catalog.insert(
                            name,
                            super::auto_fix::pr_landing_fixture_activity(name, action),
                        );
                    }
                    resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
                    let (writer, _, _) = build_writer_and_sinks(&row.join("audit"), RUN_ID);
                    let result = github_quota::with_scoped_guard(
                        store,
                        GithubQuotaPolicy::default(),
                        || {
                            execute_job_with_resume(
                                &job,
                                json!({"task_ids": [TASK_ID], "completion": "done"}),
                                RUN_ID,
                                writer.clone(),
                                &host,
                                None,
                            )
                        },
                    );
                    let error = result.unwrap_err();
                    if operation == "rebase" || operation == "base_refresh_merge" {
                        let DispatchError::DeliveryRefused {
                            refusal, message, ..
                        } = error
                        else {
                            panic!("expected hold: {error}")
                        };
                        assert_eq!(refusal, DeliveryRefusal::ForgeObservationUnavailable);
                        let reset_text =
                            chrono::DateTime::from_timestamp(i64::try_from(reset).unwrap(), 0)
                                .unwrap()
                                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
                        assert!(message.contains(&reset_text), "{message}");
                        assert!(
                            !writer
                                .events_snapshot()
                                .unwrap()
                                .iter()
                                .any(|event| matches!(
                                    event.kind,
                                    V2AuditEventKind::FinalRecoveryAttempted { .. }
                                ))
                        );
                        assert!(
                            !locked(&host.scripted_inputs).contains_key("applied_final_recovery")
                        );
                    } else {
                        assert!(
                            !matches!(
                                error,
                                DispatchError::DeliveryRefused {
                                    refusal: DeliveryRefusal::ForgeObservationUnavailable,
                                    ..
                                }
                            ),
                            "{error}"
                        );
                    }
                    assert!(fx.merge_requests().is_empty());
                    assert_eq!(host.status(TASK_ID), TaskStatus::Review);
                });
            }
        },
    );
}

#[test]
fn repaired_quota_preserves_watch_only_and_claimed_refusals() {
    use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore};
    isolated(
        "completion_observation::repaired_quota_preserves_watch_only_and_claimed_refusals",
        |sandbox| {
            for claimed in [false, true] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = fx_host(row);
                    open_for_completion(&fx, &host);
                    seed_completion_mutation(&host, "rebase", &fx.candidate);
                    let now = u64::try_from(Utc::now().timestamp()).unwrap();
                    let reset = now + 300;
                    fs::write(
                        fx.forge.join("merge-quota-limit"),
                        json!({"resources": {
                            "core": {"limit": 5000, "remaining": 0, "reset": reset},
                            "graphql": {"limit": 5000, "remaining": 4000, "reset": reset}
                        }})
                        .to_string(),
                    )
                    .unwrap();
                    let store = GithubQuotaStore::new(fx.forge.join("quota-held"));
                    store.record_throttle(
                        &GithubQuotaPolicy::default(),
                        &github_quota::inherited_account_key(&orbit_common::Env::capture()),
                        github_quota::RESOURCE_CORE,
                        &orbit_common::ProviderReadThrottle {
                            reset_epoch_seconds: Some(reset),
                            ..Default::default()
                        },
                        now,
                    );
                    let mut input = fx.complete_input();
                    if claimed {
                        input["claimed"] = json!(true);
                    } else {
                        input["completion"] = json!("review");
                    }
                    let error = github_quota::with_scoped_guard(
                        store,
                        GithubQuotaPolicy::default(),
                        || action(&host, "pr_complete", &input),
                    )
                    .unwrap_err();
                    let hold = error
                        .private_vcs_failure()
                        .and_then(|failure| failure.read_throttle.as_ref())
                        .and_then(|throttle| throttle.local_core_hold.as_ref())
                        .expect("typed core refusal");
                    assert_eq!(hold.fallback, None);
                    assert!(fx.merge_requests().is_empty());
                });
            }
        },
    );
}

fn plant_configured_policy(fx: &Fixture) {
    fx.script_checks(&["policy"]);
    fx.write_forge(
        "policy-rollups",
        format!(
            "{}\n",
            json!({
                "__typename": "CheckRun",
                "name": "lint",
                "status": "COMPLETED",
                "conclusion": "SUCCESS",
                "isRequired": false,
                "checkSuite": {"app": {"databaseId": 15368}, "workflowRun": null},
            })
        ),
    );
    fx.write_forge("policy-merge-state", "CLEAN");
    fx.write_forge(
        "required-rules",
        json!([{
            "type": "required_status_checks",
            "parameters": {"required_status_checks": [{"context": "lint"}]}
        }])
        .to_string(),
    );
    fx.write_forge(
        "classic-protection",
        r#"{
            "url":"https://api.github.com/repos/acme/repo/branches/agent-main/protection",
            "enforce_admins":{"enabled":false},
            "required_signatures":{"enabled":false}
        }"#,
    );
}

pub(super) fn complete_through_custom_host(
    fx: &Fixture,
    host: &CustomPrReaderHost<'_>,
) -> Res<Value> {
    let mut input = fx.complete_ungated_input();
    input["max_wait_seconds"] = json!(30);
    execute_deterministic_action(
        host,
        "pr_complete",
        &json!({}),
        &input,
        false,
        &HashMap::new(),
        None,
    )
}

#[test]
fn status_only_pr_reader_uses_private_reads_without_hiding_bound_failures_or_granting_writes() {
    isolated(
        "completion_observation::status_only_pr_reader_uses_private_reads_without_hiding_bound_failures_or_granting_writes",
        |sandbox| {
            // 1. An observe-only Reader with a working private required-check
            //    route completes a PR through the normal configured gate.
            in_fresh_row(sandbox, |row| {
                let (fx, inner) = fx_host(row);
                open_for_completion(&fx, &inner);
                plant_configured_policy(&fx);
                let probe = ReaderProbe::default();
                let reader = ObserveOnlyReader {
                    inner: &inner,
                    probe: &probe,
                };
                let direct = orbit_engine::pr::Reader::read(
                    &reader,
                    orbit_engine::pr::Query::RequiredChecks(json!({})),
                )
                .expect_err("status-only Reader::read default still fails closed");
                assert!(
                    matches!(direct, OrbitError::PrReaderStatusOnly),
                    "expected typed status-only error, got {direct:?}"
                );
                let host = CustomPrReaderHost {
                    inner: &inner,
                    reader: &reader,
                    git: None,
                    probe: &probe,
                    deny_mutations: false,
                };
                let completed = complete_through_custom_host(&fx, &host)
                    .unwrap_or_else(|error| panic!("observe-only host must land: {error}"));
                assert_eq!(completed["merge"]["merged"], true);
                assert_landed_exactly(&fx, &inner, &fx.candidate, "observe-only host");
                assert!(
                    *probe.observe_calls.lock().unwrap() > 0,
                    "custom observe() must be used for status reads"
                );
                assert!(
                    probe
                        .private_inputs
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|(op, input)| {
                            op == "pr.required_checks" && input["policy_rest_only"] == true
                        }),
                    "configured required-check gate must fall back to pr.required_checks: {:?}",
                    *probe.private_ops.lock().unwrap()
                );
            });

            // 2. A fully bound Reader's own read failure remains visible, even
            //    when its message matches the legacy status-only text, and
            //    never falls back to the private required-check route or merges.
            in_fresh_row(sandbox, |row| {
                let (fx, inner) = fx_host(row);
                open_for_completion(&fx, &inner);
                plant_configured_policy(&fx);
                let probe = ReaderProbe::default();
                let reader = FailingBoundReader {
                    inner: &inner,
                    probe: &probe,
                    message: "PR reader supports status only",
                };
                let host = CustomPrReaderHost {
                    inner: &inner,
                    reader: &reader,
                    git: None,
                    probe: &probe,
                    deny_mutations: false,
                };
                let error = complete_through_custom_host(&fx, &host)
                    .expect_err("bound reader failure must remain visible");
                let message = error.to_string();
                assert!(
                    message.contains("required-check evidence is unavailable")
                        && message.contains("PR reader supports status only"),
                    "{message}"
                );
                assert!(
                    *probe.read_calls.lock().unwrap() > 0,
                    "bound reader read() must be called"
                );
                let private_ops = probe.private_ops.lock().unwrap();
                assert!(
                    !private_ops.iter().any(|op| op == "pr.required_checks"),
                    "bound reader failure must not fall back to private reads: {private_ops:?}"
                );
                assert!(
                    !private_ops.iter().any(|op| op == "pr.merge"),
                    "bound reader failure must not merge: {private_ops:?}"
                );
                assert_nothing_landed(&fx, &inner, TaskStatus::Review, "bound reader failure");
            });

            // 3. Read compatibility grants no merge or publication authority
            //    when pr_publisher and pr_merger are Binding::Unavailable.
            in_fresh_row(sandbox, |row| {
                let (fx, inner) = fx_host(row);
                open_for_completion(&fx, &inner);
                plant_configured_policy(&fx);
                let probe = ReaderProbe::default();
                let reader = ObserveOnlyReader {
                    inner: &inner,
                    probe: &probe,
                };
                let host = CustomPrReaderHost {
                    inner: &inner,
                    reader: &reader,
                    git: None,
                    probe: &probe,
                    deny_mutations: true,
                };
                let error = complete_through_custom_host(&fx, &host)
                    .expect_err("read compatibility must not grant merge authority");
                assert!(
                    error
                        .to_string()
                        .contains("PR merge requires an owner merger"),
                    "{error}"
                );
                let private_ops = probe.private_ops.lock().unwrap();
                assert!(
                    private_ops.iter().any(|op| op == "pr.required_checks"),
                    "required checks still ran via private read fallback: {private_ops:?}"
                );
                assert!(
                    !private_ops.iter().any(|op| op == "pr.merge"),
                    "pr.merge must not be dispatched when pr_merger is Unavailable: {private_ops:?}"
                );
                assert_nothing_landed(&fx, &inner, TaskStatus::Review, "no merge authority");
            });

            in_fresh_row(sandbox, |row| {
                let (fx, inner) = fx_host(row);
                let probe = ReaderProbe::default();
                let reader = ObserveOnlyReader {
                    inner: &inner,
                    probe: &probe,
                };
                let host = CustomPrReaderHost {
                    inner: &inner,
                    reader: &reader,
                    git: None,
                    probe: &probe,
                    deny_mutations: true,
                };
                let error = execute_deterministic_action(
                    &host,
                    "pr_open",
                    &json!({}),
                    &fx.open_input(&fx.candidate, &fx.base_sha),
                    false,
                    &HashMap::new(),
                    None,
                )
                .expect_err("read compatibility must not grant publication authority");
                assert!(
                    error
                        .to_string()
                        .contains("PR publication capability unavailable"),
                    "{error}"
                );
                let private_ops = probe.private_ops.lock().unwrap();
                assert!(
                    !private_ops.iter().any(|op| op == "pr.create"),
                    "pr.create must not be dispatched when pr_publisher is Unavailable: {private_ops:?}"
                );
                assert!(fx.forge_lines("created-prs").is_empty());
            });
        },
    );
}

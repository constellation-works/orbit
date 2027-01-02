//! Public operator retry of the existing authorized landing.

use orbit_common::env_vars::{HOME, ORBIT_MANAGED_RUN_CONTEXT, ORBIT_RUN_ID};
use orbit_core::app::task;
use orbit_core::unit::landing;
use orbit_engine::HostEnvironment;
use orbit_engine::ReviewGate;

use super::*;

/// Reproduces the missing public same-handoff retry seam. The old stopped
/// attempt survives, the normal landing action completes, and replay keeps
/// naming that one run after completion without changing the leaf binding.
fn a_stopped_authorized_handoff_retries_once_through_the_public_operator_tool() {
    let evidence = json!({
        "schema_version":1, "kind":"owner_landing_refusal",
        "reason":{"value":"required provider review was not yet satisfied"},
        "observation":{"required_checks":{"state":"not_collected"}},
    });
    let (owner, task, request, stopped) =
        retry_fixture_with_evidence(true, Some(JobRunState::Cancelled), &evidence.to_string());
    let runtime = &owner.pair.wire.owner;
    let before = owner.pair.owner_task(&task);
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let call = || {
        let reserved = barrier.clone();
        let open = barrier.clone();
        orbit_core::test_support::with_landing_retry_reservation_hook(
            move || {
                reserved.wait();
            },
            || {
                #[cfg(unix)]
                {
                    orbit_core::test_support::with_pipeline_worker_log_open_hook(
                        move |path| {
                            let directory = std::fs::metadata(path.parent().unwrap()).unwrap();
                            use std::os::unix::fs::MetadataExt;
                            let _ = writeln!(
                                std::io::stderr(),
                                "successor create-open rendezvous: path={} directory=({}, {}, {})",
                                path.display(),
                                directory.dev(),
                                directory.ino(),
                                directory.nlink()
                            );
                            open.wait();
                        },
                        || retry_tool(runtime, &request, McpCapability::Operator),
                    )
                }
                #[cfg(not(unix))]
                {
                    let _ = open;
                    retry_tool(runtime, &request, McpCapability::Operator)
                }
            },
        )
    };
    let responses = std::thread::scope(|scope| {
        let a = scope.spawn(call);
        let b = scope.spawn(call);
        [a.join().unwrap().unwrap(), b.join().unwrap().unwrap()]
    });
    // Both submissions really launch pending workers in this fixture. Own all
    // of them, including duplicate delivery, before landing or dropping roots.
    let successor = responses[0]["run_id"].as_str().unwrap();
    let launched = responses.iter().filter(|r| r["submitted"] == true).count();
    owner.workers.own_count(successor, launched).unwrap();
    let response = &responses[0];
    assert_eq!(
        response["run_id"], responses[1]["run_id"],
        "concurrent same-key calls resolve one run"
    );
    assert_eq!(response["attempt"], stopped.attempt + 1);
    let replay = retry_tool(runtime, &request, McpCapability::Operator).unwrap();
    assert_eq!(response["run_id"], replay["run_id"]);
    assert_eq!(replay["submitted"], false);
    assert_eq!(
        landing::landing_attempts(runtime.stored()).unwrap()[0].attempt,
        stopped.attempt + 1
    );
    let historical =
        landing::landing_attempt_record(runtime.stored(), &request.handoff_id, stopped.attempt)
            .unwrap()
            .unwrap();
    assert_eq!(
        historical, stopped,
        "retry retains the original stop and run"
    );
    let landed = owner.land(&task).unwrap();
    assert_eq!(landed["phase"], "landed");
    assert_eq!(owner.pair.owner_status(&task), "done");
    assert_eq!(
        landing::landing_attempt_record(runtime.stored(), &request.handoff_id, stopped.attempt)
            .unwrap(),
        Some(stopped),
        "completed same-handoff retry preserves the first failed-attempt diagnostic"
    );
    let completed_replay = retry_tool(runtime, &request, McpCapability::Operator).unwrap();
    assert_eq!(completed_replay["run_id"], response["run_id"]);
    let after = owner.pair.owner_task(&task);
    assert_eq!(after["job_run_id"], before["job_run_id"]);
    assert_eq!(after["job_run_machine"], before["job_run_machine"]);
    assert_eq!(
        git(&owner.pair.owner_repo, &["rev-parse", "main"]).trim(),
        request.expected_candidate_commit
    );
}

/// A real cancelled owner run leaves its attempt dispatched. Recovery must
/// prove that exact terminal run, preserve it, and reserve one normal retry.
fn terminal_owner_jobs_reconcile_dispatched_attempts_through_the_operator_tool() {
    for terminal in [JobRunState::Cancelled, JobRunState::Failed] {
        let (owner, task, request, prior) = retry_fixture(false, Some(terminal));
        let runtime = &owner.pair.wire.owner;
        let jobs = &owner.pair.follower_jobs;
        let original_run = prior.job_run_id.as_deref().unwrap();
        let before = owner.pair.owner_task(&task);
        let accepted = owner.accepted(&prior.claim_id);
        let original = jobs.get_job_run(original_run).unwrap().unwrap();
        assert_eq!(original.state, terminal);
        let responses = std::thread::scope(|scope| {
            let a = scope.spawn(|| retry_tool(runtime, &request, McpCapability::Operator));
            let b = scope.spawn(|| retry_tool(runtime, &request, McpCapability::Operator));
            [a.join().unwrap().unwrap(), b.join().unwrap().unwrap()]
        });
        assert_eq!(responses[0]["run_id"], responses[1]["run_id"]);
        let successor = responses[0]["run_id"].as_str().unwrap();
        let launched = responses.iter().filter(|r| r["submitted"] == true).count();
        owner.workers.own_count(successor, launched).unwrap();
        assert_eq!(responses[0]["attempt"], prior.attempt + 1);
        // The first response could have been lost: identical replay names the
        // same run; a changed payload cannot reuse the durable request key.
        assert_eq!(
            retry_tool(runtime, &request, McpCapability::Operator).unwrap()["run_id"],
            responses[0]["run_id"]
        );
        let mut changed = request.clone();
        changed.reason = "changed decision".into();
        assert!(retry_tool(runtime, &changed, McpCapability::Operator).is_err());
        let history =
            landing::landing_attempt_record(runtime.stored(), &request.handoff_id, prior.attempt)
                .unwrap()
                .unwrap();
        assert_eq!(history.state, LandingAttemptState::Stopped);
        assert_eq!(history.job_run_id, prior.job_run_id);
        assert_eq!(history.claim_id, prior.claim_id);
        assert_eq!(history.authorization_id, prior.authorization_id);
        assert!(history.evidence.as_deref().unwrap().contains(original_run));
        assert_eq!(jobs.get_job_run(original_run).unwrap().unwrap(), original);
        assert_eq!(owner.accepted(&prior.claim_id), accepted);
        assert_eq!(owner.land(&task).unwrap()["phase"], "landed");
        assert_eq!(owner.pair.owner_status(&task), "done");
        let after = owner.pair.owner_task(&task);
        assert_eq!(before["job_run_id"], after["job_run_id"]);
        assert_eq!(before["job_run_machine"], after["job_run_machine"]);
        assert_eq!(
            retry_tool(runtime, &request, McpCapability::Operator).unwrap()["run_id"],
            responses[0]["run_id"]
        );
    }
}

/// Unknown/foreign evidence and live owner work never become dispatch
/// authority, including when an unresolved external intent exists.
fn dispatched_retry_requires_exact_terminal_owner_evidence() {
    for case in [
        "pending",
        "running",
        "missing",
        "foreign",
        "missing_with_intent",
    ] {
        let (owner, _task, mut request, mut prior) = retry_fixture(false, None);
        let runtime = &owner.pair.wire.owner;
        let jobs = &owner.pair.follower_jobs;
        let run_id = prior.job_run_id.as_deref().unwrap();
        match case {
            "pending" => {}
            "running" => {
                jobs.mark_job_run_running(run_id, Utc::now(), owner.workers.pid(run_id).unwrap())
                    .unwrap();
            }
            "missing" | "missing_with_intent" => {
                if case == "missing_with_intent" {
                    publish_retry_intent(&owner, &prior);
                }
                owner.finish_landing_worker(run_id, JobRunState::Cancelled);
                jobs.delete_job_run(run_id).unwrap();
            }
            "foreign" => {
                // Attach a real terminal owner job with matching-looking input
                // but without this attempt's dispatch key. Worker/foreign labels
                // and a terminal status cannot substitute for the exact binding.
                ReviewGate::record_handoff_landing(
                    &orbit_core::test_support::EngineHost::new(runtime),
                    &orbit_engine::HandoffLandingUpdate {
                        handoff_id: request.handoff_id.clone(),
                        step: orbit_engine::HandoffLandingStep::Stop { repairable: false },
                        observed: None,
                        evidence: "prepare mismatched attachment".into(),
                    },
                )
                .unwrap();
                let auth = ClaimInvocation::trusted_operator(
                    prior.task_id.clone(),
                    prior.claim_id.clone(),
                    "operator".into(),
                );
                task::mutate_execution_claim(
                    runtime.host(),
                    Some(&auth),
                    "fixture-open",
                    &ClaimMutation::DispatchLanding {
                        handoff_id: request.handoff_id.clone(),
                        job_run_id: None,
                    },
                )
                .unwrap();
                let foreign = jobs
                    .insert_job_run(
                        orbit_core::unit::landing::LANDING_JOB,
                        1,
                        Utc::now(),
                        Some(json!({"handoff_id": request.handoff_id, "task_id": prior.task_id})),
                        None,
                    )
                    .unwrap();
                jobs.finalize_job_run(&foreign.run_id, JobRunState::Cancelled, Utc::now(), None)
                    .unwrap();
                task::mutate_execution_claim(
                    runtime.host(),
                    Some(&auth),
                    "fixture-attach",
                    &ClaimMutation::DispatchLanding {
                        handoff_id: request.handoff_id.clone(),
                        job_run_id: Some(foreign.run_id),
                    },
                )
                .unwrap();
                prior = landing::landing_attempts(runtime.stored())
                    .unwrap()
                    .remove(0);
                request.expected_latest_attempt = prior.attempt;
            }
            _ => unreachable!(),
        }
        let before = landing::landing_attempts(runtime.stored()).unwrap();
        assert!(
            retry_tool(runtime, &request, McpCapability::Operator).is_err(),
            "{case}"
        );
        assert_eq!(
            landing::landing_attempts(runtime.stored()).unwrap(),
            before,
            "{case}"
        );
        if matches!(case, "missing" | "foreign" | "missing_with_intent") {
            assert!(
                landing::land_handoff(runtime, &request.handoff_id).is_err(),
                "the shared dispatch boundary also refuses {case} evidence"
            );
            assert_eq!(
                landing::landing_attempts(runtime.stored()).unwrap(),
                before,
                "{case}"
            );
        }
        assert!(
            jobs.automation_job_for_key(&format!(
                "landing:{}:{}",
                request.handoff_id,
                prior.attempt + 1
            ))
            .unwrap()
            .is_none(),
            "{case}"
        );
    }
}

/// A live owner job refuses even a request whose expected attempt or state is
/// wrong, before the candidate is observed: the job could otherwise reach the
/// expected state while observation is still running.
fn a_live_landing_job_refuses_mismatched_retries_before_observation() {
    let (owner, _task, request, prior) = retry_fixture(false, None);
    let runtime = &owner.pair.wire.owner;
    assert_eq!(prior.state, LandingAttemptState::Dispatched);
    let mut stopped_early = request.clone();
    stopped_early.expected_latest_state = LandingAttemptState::Stopped;
    let mut other_attempt = request.clone();
    other_attempt.expected_latest_attempt = prior.attempt + 1;
    // Any candidate observation now fails with its own error.
    git(
        &owner.pair.owner_repo,
        &["branch", "-m", "main", "unavailable-target"],
    );
    let before = landing::landing_attempts(runtime.stored()).unwrap();
    for mismatched in [&stopped_early, &other_attempt] {
        let error = retry_tool(runtime, mismatched, McpCapability::Operator).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("a landing job is still live; retry refused"),
            "{error}"
        );
        assert_eq!(landing::landing_attempts(runtime.stored()).unwrap(), before);
    }
    assert!(
        owner
            .pair
            .follower_jobs
            .automation_job_for_key(&format!(
                "landing:{}:{}",
                request.handoff_id,
                prior.attempt + 1
            ))
            .unwrap()
            .is_none()
    );
    // Control: without a live job the same request reaches observation.
    owner.finish_landing_worker(prior.job_run_id.as_deref().unwrap(), JobRunState::Cancelled);
    let error = retry_tool(runtime, &stopped_early, McpCapability::Operator).unwrap_err();
    assert!(
        error.to_string().contains("local base ref 'main'"),
        "{error}"
    );
}

fn publish_retry_intent(owner: &OwnerLocal, prior: &LandingAttempt) {
    let accepted = owner.accepted(&prior.claim_id);
    ReviewGate::record_handoff_landing(
        &orbit_core::test_support::EngineHost::new(&owner.pair.wire.owner),
        &orbit_engine::HandoffLandingUpdate {
            handoff_id: prior.handoff_id.clone(),
            step: orbit_engine::HandoffLandingStep::PublishIntent {
                intent_id: "uncertain-owner-merge".into(),
            },
            observed: Some(accepted.handoff.candidate),
            evidence: "owner sent merge before terminal job outcome".into(),
        },
    )
    .unwrap();
}

/// Retry preserves uncertainty until the normal consumer reads the target.
/// A merged target completes without moving it again; an unreadable target
/// refuses before clearing the intent or performing a new merge.
fn terminal_job_retry_reconciles_external_intent_before_landing() {
    for case in ["not_merged", "already_merged", "unreadable"] {
        let (owner, task, request, prior) = retry_fixture(false, Some(JobRunState::Cancelled));
        let runtime = &owner.pair.wire.owner;
        publish_retry_intent(&owner, &prior);
        retry_tool(runtime, &request, McpCapability::Operator).unwrap();
        assert_eq!(
            task::resolve_execution_claims(runtime.stored())
                .unwrap()
                .into_iter()
                .find(|c| c.claim.claim_id == prior.claim_id)
                .unwrap()
                .unresolved_merge_intent
                .as_deref(),
            Some("uncertain-owner-merge")
        );
        if case == "already_merged" {
            git(
                &owner.pair.owner_repo,
                &["merge", "--ff-only", &request.expected_candidate_commit],
            );
        } else if case == "unreadable" {
            git(
                &owner.pair.owner_repo,
                &["branch", "-m", "main", "unavailable-target"],
            );
            assert!(owner.land(&task).is_err());
            assert_eq!(
                task::resolve_execution_claims(runtime.stored())
                    .unwrap()
                    .into_iter()
                    .find(|c| c.claim.claim_id == prior.claim_id)
                    .unwrap()
                    .unresolved_merge_intent
                    .as_deref(),
                Some("uncertain-owner-merge")
            );
            assert_eq!(
                git(&owner.pair.owner_repo, &["rev-parse", "HEAD"]).trim(),
                request.expected_base_commit
            );
            git(
                &owner.pair.owner_repo,
                &["branch", "-m", "unavailable-target", "main"],
            );
        }
        assert_eq!(owner.land(&task).unwrap()["phase"], "landed");
        assert_eq!(
            git(&owner.pair.owner_repo, &["rev-parse", "main"]).trim(),
            request.expected_candidate_commit
        );
        assert!(
            task::resolve_execution_claims(runtime.stored())
                .unwrap()
                .into_iter()
                .find(|c| c.claim.claim_id == prior.claim_id)
                .unwrap()
                .unresolved_merge_intent
                .is_none()
        );
        // A landed claim has no fresh retry authority even with a new key.
        let mut fresh = request.clone();
        fresh.request_key = "after-completion".into();
        assert!(retry_tool(runtime, &fresh, McpCapability::Operator).is_err());
    }
}

fn replica_and_managed_callers_cannot_recover_a_terminal_owner_job() {
    let (owner, _task, request, prior) = retry_fixture(false, Some(JobRunState::Cancelled));
    let runtime = &owner.pair.wire.owner;
    let before = landing::landing_attempts(runtime.stored()).unwrap();
    let replica = orbit_core::runtime::with_coordination_write_owner(
        runtime.clone(),
        Some("another-owner".into()),
    );
    assert!(retry_tool(&replica, &request, McpCapability::Operator).is_err());
    assert!(retry_tool(runtime, &request, McpCapability::Agent).is_err());
    {
        let run_id = prior.job_run_id.as_deref().expect("owner landing run id");
        let _managed = orbit_common::test_env::scoped([
            (ORBIT_MANAGED_RUN_CONTEXT, Some("1")),
            (ORBIT_RUN_ID, Some(run_id)),
        ]);
        // The runtime reads the managed-run marker from the Env it is built with.
        let managed = orbit_core::test_support::with_runtime_env(
            runtime.clone(),
            orbit_common::Env::capture(),
        );
        let error = retry_tool(&managed, &request, McpCapability::Operator)
            .expect_err("a managed run must not retry an owner handoff");
        assert!(
            matches!(
                error,
                OrbitError::CapabilityDenied(ref reason) if reason == "managed runs cannot retry owner handoffs"
            ),
            "{error}"
        );
    }
    assert_eq!(landing::landing_attempts(runtime.stored()).unwrap(), before);
}

fn a_redacted_retry_reason_preserves_success_audit_and_replay() {
    let (owner, task, mut request, stopped) = stopped_retry_fixture();
    let runtime = &owner.pair.wire.owner;
    let home = std::env::var(HOME).unwrap();
    // Each table row has its own home. Use the fixture's home for redaction
    // throughout submission and replay instead of the process-start snapshot.
    let _home = orbit_common::test_env::scoped([(HOME, Some(home.as_str()))]);
    request.reason = format!("provider state refreshed under {home}/provider");
    let result = retry_tool(runtime, &request, McpCapability::Operator);

    // Read the durable outcome even if the tool loses its successful reply.
    let boundary = orbit_store::TaskCoordination::open(
        runtime.stored().sqlite_store().unwrap(),
        orbit_store::maintenance::task_registry::TaskRegistryStore::open(
            &orbit_store::maintenance::task_registry::task_registry_path(
                &runtime.base().global_root(),
            ),
        )
        .unwrap(),
        runtime.base().workspace_id().unwrap(),
    )
    .unwrap();
    let receipt = boundary
        .landing_retry_receipt(&request.handoff_id, &request.request_key)
        .unwrap()
        .unwrap();
    let mut sanitized_request = request.clone();
    sanitized_request.reason = "provider state refreshed under ~/provider".into();
    assert_eq!(receipt.request, sanitized_request);
    assert_eq!(receipt.attempt, stopped.attempt + 1);
    let attempt = landing::landing_attempts(runtime.stored())
        .unwrap()
        .remove(0);
    let run_id = owner
        .pair
        .follower_jobs
        .automation_job_for_key(&format!(
            "landing:{}:{}",
            request.handoff_id, receipt.attempt
        ))
        .unwrap()
        .unwrap();
    assert_eq!(attempt.job_run_id.as_deref(), Some(run_id.as_str()));
    let response = result.expect("a redacted reason must return the durably submitted retry");
    assert_eq!(response["task_id"], task);
    assert_eq!(response["run_id"], run_id);
    assert_eq!(response["attempt"], receipt.attempt);
    assert_eq!(response["submitted"], true);
    assert_eq!(response["redactions_applied"], true);

    let rows =
        orbit_core::app::audit::list_audit_events(runtime.stored(), None, None, None, None, 100)
            .unwrap();
    let audit = rows
        .iter()
        .find(|row| {
            row.command == "artifact_redaction"
                && row.tool_name.as_deref() == Some("orbit.task.retry_handoff")
                && row.task_id.as_deref() == Some(task.as_str())
        })
        .expect("retry reason redaction must be attributable to the persisted task");
    assert_eq!(audit.target_type.as_deref(), Some("task"));
    assert_eq!(audit.target_id.as_deref(), Some(task.as_str()));
    let payload: Value = serde_json::from_str(audit.arguments_json.as_deref().unwrap()).unwrap();
    assert_eq!(payload["field_path"], "reason");
    assert_eq!(payload["artifact_id"], task);
    assert!(!audit.arguments_json.as_deref().unwrap().contains(&home));

    let replay = retry_tool(runtime, &request, McpCapability::Operator).unwrap();
    assert_eq!(replay["run_id"], response["run_id"]);
    assert_eq!(replay["attempt"], response["attempt"]);
    assert_eq!(replay["submitted"], false);
    assert_eq!(
        landing::landing_attempts(runtime.stored()).unwrap(),
        vec![attempt]
    );
    assert_eq!(owner.land(&task).unwrap()["phase"], "landed");
    let settled = landing::landing_attempts(runtime.stored()).unwrap();
    let replay = retry_tool(runtime, &request, McpCapability::Operator).unwrap();
    assert_eq!(replay["run_id"], response["run_id"]);
    assert_eq!(replay["attempt"], response["attempt"]);
    assert_eq!(replay["submitted"], false);
    assert_eq!(
        landing::landing_attempts(runtime.stored()).unwrap(),
        settled
    );
    assert_eq!(
        boundary
            .landing_retry_receipt(&request.handoff_id, &request.request_key)
            .unwrap(),
        Some(receipt)
    );
    assert_eq!(
        landing::landing_attempt_record(runtime.stored(), &request.handoff_id, stopped.attempt)
            .unwrap(),
        Some(stopped)
    );
}

fn retry_tool(
    runtime: &Run,
    request: &orbit_types::workflow::handoff::LandingRetryRequest,
    capability: McpCapability,
) -> Result<Value, OrbitError> {
    let mut input = serde_json::to_value(request).unwrap();
    input["workspace"] = json!(runtime.base().workspace_id().unwrap());
    retry_tool_input(runtime, input, capability)
}

fn retry_tool_input(
    runtime: &Run,
    input: Value,
    capability: McpCapability,
) -> Result<Value, OrbitError> {
    orbit_core::test_support::EngineHost::new(runtime).run_tool_with_context(
        "orbit.task.retry_handoff",
        input,
        ToolContext {
            session_context: ToolSessionContext {
                effective_capabilities: BTreeSet::from([capability]),
                ..Default::default()
            },
            ..Default::default()
        },
    )
}

fn stopped_retry_fixture() -> (
    OwnerLocal,
    String,
    orbit_types::workflow::handoff::LandingRetryRequest,
    LandingAttempt,
) {
    retry_fixture(true, Some(JobRunState::Cancelled))
}

fn retry_fixture(
    stop: bool,
    terminal: Option<JobRunState>,
) -> (
    OwnerLocal,
    String,
    orbit_types::workflow::handoff::LandingRetryRequest,
    LandingAttempt,
) {
    retry_fixture_with_evidence(
        stop,
        terminal,
        "required provider review was not yet satisfied",
    )
}

fn retry_fixture_with_evidence(
    stop: bool,
    terminal: Option<JobRunState>,
    evidence: &str,
) -> (
    OwnerLocal,
    String,
    orbit_types::workflow::handoff::LandingRetryRequest,
    LandingAttempt,
) {
    let owner = OwnerLocal::new();
    let leaf = owner.handed_off_leaf(|checkout, _| {
        std::fs::write(checkout.join(FILE), FIRST).unwrap();
        "Outcome: success\nImplemented and validated a candidate."
    });
    let runtime = &owner.pair.wire.owner;
    let task = owner.pair.claimed_task(&leaf);
    let accepted = owner.accepted(&owner.claim_of(&leaf));
    if stop {
        ReviewGate::record_handoff_landing(
            &orbit_core::test_support::EngineHost::new(runtime),
            &orbit_engine::HandoffLandingUpdate {
                handoff_id: accepted.handoff_id.clone(),
                step: orbit_engine::HandoffLandingStep::Stop { repairable: false },
                observed: None,
                evidence: evidence.into(),
            },
        )
        .unwrap();
    }
    let stopped = landing::landing_attempts(runtime.stored())
        .unwrap()
        .remove(0);
    // Acquire the actual child before settling its run. Cancellation is public;
    // Failed is produced by the real observer after a running child exits.
    let run_id = stopped.job_run_id.as_deref().unwrap();
    owner.own_landing_worker(run_id);
    if let Some(terminal) = terminal {
        owner.finish_landing_worker(run_id, terminal);
    }

    let request = orbit_types::workflow::handoff::LandingRetryRequest {
        handoff_id: accepted.handoff_id,
        expected_candidate_commit: accepted.handoff.candidate.candidate.commit,
        expected_base_commit: accepted.handoff.candidate.base.commit,
        expected_latest_attempt: stopped.attempt,
        expected_latest_state: stopped.state,
        reason: "provider conditions now permit this exact candidate".into(),
        request_key: "operator-retry-1".into(),
    };
    (owner, task, request, stopped)
}

/// Retrying a held handoff must leave its attempt and receipt ledger alone.
#[cfg(unix)]
fn a_standing_completion_hold_refuses_retry_before_reservation() {
    use crate::external_merge_fixture::{Authority, Fixture, LAND_PR};
    use orbit_core::unit::distributed::OWNER_COMPLETION_POLICY;
    use orbit_types::task::{TaskDecision, TaskHistoryEntry};
    use orbit_types::workflow::handoff::LandingRetryRequest;
    use orbit_types::workflow::{COMPLETION_HELD_EVENT, CompletionHold, CompletionHoldField};
    use std::os::unix::fs::PermissionsExt;

    let fx = Fixture::with_config("[workflow]\ndistributed_completion = \"done\"\n");
    let handoff = fx.handed_off(LAND_PR, Authority::Stopped);
    let runtime = &fx.runtime;
    let accepted =
        orbit_core::app::review::accepted_task_handoff(runtime.stored(), &handoff.claim_id)
            .unwrap();
    let candidate = &accepted.handoff.candidate;

    // The fixture's follower handed off a real local Git revision. From this
    // point the owner reads the published PR identity through the stubbed CLI.
    let bin = PathBuf::from(std::env::var(HOME).unwrap()).join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(
        bin.join("held-pr.json"),
        json!({
            "number": LAND_PR, "state": "OPEN", "mergeable": "MERGEABLE",
            "headRefName": candidate.source_branch, "headRefOid": candidate.candidate.commit,
            "baseRefName": candidate.base_branch, "statusCheckRollup": [],
            "url": format!("https://github.com/owner/repository/pull/{LAND_PR}"),
        })
        .to_string(),
    )
    .unwrap();
    let gh = bin.join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\n[ \"$1 $2 $3\" = 'pr view {LAND_PR}' ] || exit 1\n\
             exec cat \"$HOME/bin/held-pr.json\"\n"
        ),
    )
    .unwrap();
    std::fs::set_permissions(gh, std::fs::Permissions::from_mode(0o755)).unwrap();

    let operator = ClaimInvocation::trusted_operator(
        handoff.task.clone(),
        handoff.claim_id.clone(),
        "operator".into(),
    )
    .with_handoff_observation(HandoffObservation {
        candidate: candidate.clone(),
        footprint_widening: vec![],
        required_commands: vec![],
        owner_completion_authority: Some(OWNER_COMPLETION_POLICY.into()),
        review: None,
        known_red: vec![],
        light_delivery: vec![],
    });
    task::mutate_execution_claim(
        runtime.host(),
        Some(&operator),
        "dispatch-before-hold",
        &ClaimMutation::DispatchLanding {
            handoff_id: handoff.handoff_id.clone(),
            job_run_id: None,
        },
    )
    .unwrap();
    let hold = CompletionHold {
        rule: "security-tag".into(),
        field: CompletionHoldField::Tags,
        pattern: "security".into(),
        matched: "security".into(),
        matched_task_id: None,
        run_id: "jrun-held".into(),
    };
    task::mutate_execution_claim(
        runtime.host(),
        Some(&operator),
        "attach-held-run",
        &ClaimMutation::DispatchLanding {
            handoff_id: handoff.handoff_id.clone(),
            job_run_id: Some(hold.run_id.clone()),
        },
    )
    .unwrap();
    let reason = hold.summary();
    let history = TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
        .with_note(Some(reason.clone()))
        .with_decision(Some(TaskDecision::CompletionHeld(hold.clone())));
    let engine = orbit_core::test_support::EngineHost::new(runtime);
    engine
        .record_handoff_landing_completion_hold(&handoff.handoff_id, &history, &reason)
        .unwrap();
    engine
        .record_handoff_landing(&orbit_engine::HandoffLandingUpdate {
            handoff_id: handoff.handoff_id.clone(),
            step: orbit_engine::HandoffLandingStep::Stop { repairable: false },
            observed: None,
            evidence: reason,
        })
        .unwrap();
    assert_eq!(
        fx.console_authority(&handoff.task)["operator_approved"],
        false
    );
    let before = landing::landing_attempts(runtime.stored()).unwrap();
    let prior = &before[0];
    let request = LandingRetryRequest {
        handoff_id: handoff.handoff_id,
        expected_candidate_commit: candidate.candidate.commit.clone(),
        expected_base_commit: candidate.base.commit.clone(),
        expected_latest_attempt: prior.attempt,
        expected_latest_state: LandingAttemptState::Stopped,
        reason: "approved".into(),
        request_key: "held-pr-retry".into(),
    };

    let error = orbit_core::test_support::with_landing_retry_reservation_hook(
        || panic!("a standing hold allowed a durable retry reservation"),
        || retry_tool(runtime, &request, McpCapability::Operator),
    )
    .expect_err("a reason cannot authorize a new run through a standing hold");
    let message = error.to_string();
    assert!(message.contains("security-tag"), "{message}");
    assert!(message.contains("merge it on GitHub"), "{message}");
    let stores = runtime.stored().stores();
    assert!(
        stores
            .tasks()
            .landing_retry_receipt(&request.handoff_id, &request.request_key)
            .unwrap()
            .is_none()
    );
    assert!(
        stores
            .jobs()
            .automation_job_for_key(&format!(
                "landing:{}:{}",
                request.handoff_id,
                prior.attempt + 1
            ))
            .unwrap()
            .is_none()
    );
    assert_eq!(landing::landing_attempts(runtime.stored()).unwrap(), before);
    assert!(matches!(
        fx.boundary()
            .current_landing_authorization(&accepted)
            .unwrap()
            .source,
        orbit_types::workflow::handoff::HandoffAuthorizationSource::OwnerPolicy { .. }
    ));

    // An approved landing that waits for checks can retry the same version.
    let mutate = |key, mutation| {
        task::mutate_execution_claim(runtime.host(), Some(&operator), key, &mutation)
    };
    mutate(
        "approve-held",
        ClaimMutation::ApproveHeldPullRequest {
            handoff_id: request.handoff_id.clone(),
            candidate: candidate.clone(),
            shown: Box::new(orbit_types::workflow::handoff::HeldPullRequest {
                number: LAND_PR,
                attempt: prior.attempt,
                hold: hold.clone(),
            }),
        },
    )
    .unwrap();
    let base_update = orbit_types::workflow::PrBaseUpdateReservation {
        execution: request.handoff_id.clone(),
        repository: candidate.repository.clone(),
        pr_number: LAND_PR.to_string(),
        head_sha: candidate.candidate.commit.clone(),
        head_branch: candidate.source_branch.clone(),
        base_branch: candidate.base_branch.clone(),
        base_sha: candidate.base.commit.clone(),
        deadline_ms: u64::MAX,
        evidence: json!({"cause": "inherited"}),
    };
    let error = fx
        .boundary()
        .reserve_handoff_base_update(&operator, &base_update)
        .expect_err("an approved held pull request must refuse base-update admission");
    assert!(
        error.to_string().contains("approved held pull request"),
        "{error}"
    );
    assert_eq!(
        task::get_task_history(runtime.stored(), &handoff.task)
            .unwrap()
            .iter()
            .filter(|entry| entry.event == orbit_types::workflow::PR_BASE_UPDATE_RESERVED_EVENT)
            .count(),
        0
    );
    let stop = || {
        engine
            .record_handoff_landing(&orbit_engine::HandoffLandingUpdate {
                handoff_id: request.handoff_id.clone(),
                step: orbit_engine::HandoffLandingStep::Stop { repairable: false },
                observed: None,
                evidence: "waiting for checks".into(),
            })
            .unwrap()
    };
    stop();
    let retry = |offset, key: &str| {
        ClaimMutation::RetryLanding(LandingRetryRequest {
            expected_latest_attempt: prior.attempt + offset,
            request_key: key.into(),
            ..request.clone()
        })
    };
    mutate("same-hold", retry(1, "same-hold")).unwrap();
    let changed = CompletionHold {
        run_id: "another-run".into(),
        ..hold
    };
    let history = TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
        .with_decision(Some(TaskDecision::CompletionHeld(changed.clone())));
    engine
        .record_handoff_landing_completion_hold(&request.handoff_id, &history, &changed.summary())
        .unwrap();
    stop();
    let error = mutate("new-hold", retry(2, "new-hold")).unwrap_err();
    assert!(error.to_string().contains("security-tag"), "{error}");
}

#[cfg(unix)]
crate::scenario_table!(
    held_handoff_retry,
    a_standing_completion_hold_refuses_retry_before_reservation,
);

/// Independent competing requests compare-and-reserve once. Replays keep
/// naming the winner rather than opening a further landing attempt.
fn competing_operator_retries_reserve_one_attempt_and_refuse_stale_inputs() {
    let (owner, _task, request, stopped) = retry_fixture(false, Some(JobRunState::Cancelled));
    let runtime = &owner.pair.wire.owner;
    for (field, value) in [
        ("workspace", json!("ws_foreign")),
        ("expected_candidate_commit", json!("a".repeat(40))),
        ("expected_base_commit", json!("b".repeat(40))),
        ("expected_latest_attempt", json!(stopped.attempt + 1)),
        ("expected_latest_state", json!("stopped")),
        ("reason", json!(" ")),
        ("request_key", json!("")),
        ("auto_fix", json!(true)),
        ("head_override", json!("a".repeat(40))),
    ] {
        let mut input = serde_json::to_value(&request).unwrap();
        input["workspace"] = json!(runtime.base().workspace_id().unwrap());
        input[field] = value;
        assert!(
            retry_tool_input(runtime, input, McpCapability::Operator).is_err(),
            "{field}"
        );
        assert_eq!(
            landing::landing_attempts(runtime.stored())
                .unwrap()
                .remove(0),
            stopped,
            "refusal changes no attempt: {field}"
        );
    }
    assert!(retry_tool(runtime, &request, McpCapability::Agent).is_err());
    let mut second = request.clone();
    second.request_key = "independent-retry-2".into();
    let responses = std::thread::scope(|scope| {
        let a = scope.spawn(|| retry_tool(runtime, &request, McpCapability::Operator));
        let b = scope.spawn(|| retry_tool(runtime, &second, McpCapability::Operator));
        [a.join().unwrap(), b.join().unwrap()]
    });
    assert_eq!(
        responses.iter().filter(|result| result.is_ok()).count(),
        1,
        "{responses:?}"
    );
    assert_eq!(
        landing::landing_attempts(runtime.stored()).unwrap()[0].attempt,
        stopped.attempt + 1
    );
    let winner = if responses[0].is_ok() {
        &request
    } else {
        &second
    };
    let replay = retry_tool(runtime, winner, McpCapability::Operator).unwrap();
    assert_eq!(
        replay["run_id"],
        responses.iter().find_map(|r| r.as_ref().ok()).unwrap()["run_id"]
    );
    let mut changed = winner.clone();
    changed.reason = "different decision".into();
    assert!(retry_tool(runtime, &changed, McpCapability::Operator).is_err());
}

/// A crash after atomic reservation leaves the ordinary landing outbox
/// recoverable. Losing the submission/attach reply resolves the same run key.
fn operator_retry_reservations_recover_before_submission_and_after_lost_attachment() {
    for crash in ["before_submit", "after_submit", "revoked_before_submit"] {
        let (owner, _task, request, stopped) = stopped_retry_fixture();
        let runtime = &owner.pair.wire.owner;
        let accepted = owner.accepted(&stopped.claim_id);
        let context = ClaimInvocation::trusted_operator(
            stopped.task_id.clone(),
            stopped.claim_id.clone(),
            orbit_core::runtime::context::ActorIdentity::from_env(&orbit_common::Env::capture())
                .label,
        )
        .with_handoff_observation(HandoffObservation {
            candidate: accepted.handoff.candidate.clone(),
            footprint_widening: accepted.handoff.footprint_widening.clone(),
            required_commands: accepted.required_commands,
            owner_completion_authority: Some(
                "workspace-config:workflow.distributed_completion".into(),
            ),
            review: None,
            known_red: vec![],
            light_delivery: Vec::new(),
        });
        // The same public coordination transaction used by the operator boundary,
        // interrupted before a job is submitted, with no timing or load injection.
        task::mutate_execution_claim(
            runtime.host(),
            Some(&context),
            "landing-retry:operator-retry-1",
            &ClaimMutation::RetryLanding(request.clone()),
        )
        .unwrap();
        assert_eq!(
            landing::landing_attempts(runtime.stored()).unwrap()[0].job_run_id,
            None
        );
        if crash == "revoked_before_submit" {
            orbit_core::app::review::revoke_handoff_as_operator(
                runtime.host(),
                &request.handoff_id,
                &orbit_core::app::review::ExpectedCandidate {
                    candidate_commit: request.expected_candidate_commit.clone(),
                    base_commit: request.expected_base_commit.clone(),
                },
                "operator",
                "authority withdrawn before retry submission",
                "operator-revoke",
                "revoke-reserved",
            )
            .unwrap();
            assert!(retry_tool(runtime, &request, McpCapability::Operator).is_err());
            assert!(
                owner
                    .pair
                    .follower_jobs
                    .automation_job_for_key(&format!(
                        "landing:{}:{}",
                        request.handoff_id,
                        stopped.attempt + 1
                    ))
                    .unwrap()
                    .is_none()
            );
            continue;
        }
        let run_id = if crash == "after_submit" {
            // Public job persistence boundary, interrupted after the deterministic
            // action-key admission and before attachment; no synthetic timing.
            let admission = owner
                .pair
                .follower_jobs
                .insert_automation_job_run(
                    orbit_core::unit::landing::LANDING_JOB,
                    json!({"handoff_id": request.handoff_id, "task_id": stopped.task_id}),
                    &format!("landing:{}:{}", request.handoff_id, stopped.attempt + 1),
                )
                .unwrap();
            let orbit_store::contract::KeyedJobRunAdmission::Admitted(run) = admission else {
                panic!("one new run")
            };
            // This crash window intentionally stops at persistence: no worker
            // was launched, so fixture teardown has no child to acquire/reap.
            owner.workers.persisted_only(&run.run_id);
            run.run_id
        } else {
            let recovered = landing::dispatch_landing_requests(runtime)
                .unwrap()
                .remove(0);
            assert_eq!(recovered.attempt, stopped.attempt + 1);
            recovered.run_id
        };
        let replay = retry_tool(runtime, &request, McpCapability::Operator).unwrap();
        assert_eq!(replay["run_id"], run_id);
        assert_eq!(replay["submitted"], false);
        assert_eq!(
            landing::landing_attempts(runtime.stored()).unwrap()[0]
                .job_run_id
                .as_deref(),
            Some(run_id.as_str())
        );
        assert_eq!(
            retry_tool(runtime, &request, McpCapability::Operator).unwrap()["run_id"],
            run_id
        );
        if crash == "after_submit" {
            owner
                .pair
                .follower_jobs
                .mark_job_run_running(&run_id, Utc::now(), std::process::id())
                .unwrap();
            ReviewGate::record_handoff_landing(
                &orbit_core::test_support::EngineHost::new(runtime),
                &orbit_engine::HandoffLandingUpdate {
                    handoff_id: request.handoff_id.clone(),
                    step: orbit_engine::HandoffLandingStep::PublishIntent {
                        intent_id: "live-owner-intent".into(),
                    },
                    observed: Some(accepted.handoff.candidate.clone()),
                    evidence: "owner job is still carrying the external intent".into(),
                },
            )
            .unwrap();
            let mut competing = request.clone();
            competing.request_key = "another-live-retry".into();
            competing.expected_latest_attempt = stopped.attempt + 1;
            competing.expected_latest_state = LandingAttemptState::Dispatched;
            let before = landing::landing_attempts(runtime.stored()).unwrap();
            assert!(
                retry_tool(runtime, &competing, McpCapability::Operator).is_err(),
                "a live owner job cannot get a second uncertain-intent attempt"
            );
            assert_eq!(landing::landing_attempts(runtime.stored()).unwrap(), before);
        }
    }
}

fn revoked_changed_and_repair_pending_handoffs_refuse_operator_retry() {
    for case in ["revoked", "changed_candidate", "repair_pending"] {
        let (owner, task, request, stopped) = retry_fixture(false, Some(JobRunState::Cancelled));
        let runtime = &owner.pair.wire.owner;
        match case {
            "revoked" => {
                orbit_core::app::review::revoke_handoff_as_operator(
                    runtime.host(),
                    &request.handoff_id,
                    &orbit_core::app::review::ExpectedCandidate {
                        candidate_commit: request.expected_candidate_commit.clone(),
                        base_commit: request.expected_base_commit.clone(),
                    },
                    "operator",
                    "authority withdrawn",
                    "operator-revoke",
                    "revoke-before-retry",
                )
                .unwrap();
            }
            "changed_candidate" => {
                let accepted = owner.accepted(&stopped.claim_id);
                let worktrees = git(&owner.pair.owner_repo, &["worktree", "list", "--porcelain"]);
                let path = worktrees
                    .split("\n\n")
                    .find(|entry| {
                        entry.lines().any(|line| {
                            line == format!(
                                "branch refs/heads/{}",
                                accepted.handoff.candidate.source_branch
                            )
                        })
                    })
                    .unwrap()
                    .lines()
                    .next()
                    .unwrap()
                    .strip_prefix("worktree ")
                    .unwrap();
                git(
                    Path::new(path),
                    &[
                        "commit",
                        "-q",
                        "--allow-empty",
                        "-m",
                        "Changed source after validation",
                    ],
                );
            }
            "repair_pending" => {
                landing::land_handoff(runtime, &request.handoff_id).unwrap();
                owner.base_moves(MOVED);
                owner.land(&task).unwrap_err();
                assert_eq!(owner.claim_phase(&stopped.claim_id), "repair_pending");
            }
            _ => unreachable!(),
        }
        let before = landing::landing_attempts(runtime.stored()).unwrap();
        assert!(
            retry_tool(runtime, &request, McpCapability::Operator).is_err(),
            "{case}"
        );
        assert_eq!(
            landing::landing_attempts(runtime.stored()).unwrap(),
            before,
            "{case} preserves all attempts"
        );
    }
}

crate::scenario_table!(
    public_owner_handoff_retry_scenarios,
    terminal_owner_jobs_reconcile_dispatched_attempts_through_the_operator_tool,
    dispatched_retry_requires_exact_terminal_owner_evidence,
    a_live_landing_job_refuses_mismatched_retries_before_observation,
    terminal_job_retry_reconciles_external_intent_before_landing,
    replica_and_managed_callers_cannot_recover_a_terminal_owner_job,
    a_redacted_retry_reason_preserves_success_audit_and_replay,
    a_stopped_authorized_handoff_retries_once_through_the_public_operator_tool,
    competing_operator_retries_reserve_one_attempt_and_refuse_stale_inputs,
    operator_retry_reservations_recover_before_submission_and_after_lost_attachment,
    revoked_changed_and_repair_pending_handoffs_refuse_operator_retry,
    an_operator_retry_and_revoke_bound_their_reason_and_key_in_core
);

/// Retry and revoke bound their reason and replay key in core, so the tool and
/// the dashboard refuse the same input before any attempt is reserved. Padded
/// candidate and base commits are trimmed before the candidate check.
fn an_operator_retry_and_revoke_bound_their_reason_and_key_in_core() {
    let evidence = json!({
        "schema_version":1, "kind":"owner_landing_refusal",
        "reason":{"value":"required provider review was not yet satisfied"},
        "observation":{"required_checks":{"state":"not_collected"}},
    });
    let (owner, _task, request, _stopped) =
        retry_fixture_with_evidence(true, Some(JobRunState::Cancelled), &evidence.to_string());
    let runtime = &owner.pair.wire.owner;

    let mut long_reason = request.clone();
    long_reason.reason = "r".repeat(2001);
    let error = retry_tool(runtime, &long_reason, McpCapability::Operator).unwrap_err();
    assert!(matches!(error, OrbitError::InvalidInput(_)), "{error}");
    let mut spaced_key = request.clone();
    spaced_key.request_key = "has space".into();
    let error = retry_tool(runtime, &spaced_key, McpCapability::Operator).unwrap_err();
    assert!(matches!(error, OrbitError::InvalidInput(_)), "{error}");

    let exact = orbit_core::app::review::ExpectedCandidate {
        candidate_commit: request.expected_candidate_commit.clone(),
        base_commit: request.expected_base_commit.clone(),
    };
    let error = orbit_core::app::review::revoke_handoff_as_operator(
        runtime.host(),
        &request.handoff_id,
        &exact,
        "operator",
        &"r".repeat(2001),
        "operator-revoke",
        "revoke-bound",
    )
    .unwrap_err();
    assert!(matches!(error, OrbitError::InvalidInput(_)), "{error}");
    let error = orbit_core::app::review::revoke_handoff_as_operator(
        runtime.host(),
        &request.handoff_id,
        &exact,
        "operator",
        "withdrawn",
        "operator-revoke",
        "has space",
    )
    .unwrap_err();
    assert!(matches!(error, OrbitError::InvalidInput(_)), "{error}");

    let padded = orbit_core::app::review::ExpectedCandidate {
        candidate_commit: format!(" {} ", request.expected_candidate_commit),
        base_commit: format!(" {} ", request.expected_base_commit),
    };
    orbit_core::app::review::revoke_handoff_as_operator(
        runtime.host(),
        &request.handoff_id,
        &padded,
        "operator",
        " withdrawn ",
        "operator-revoke",
        "revoke-trimmed",
    )
    .expect("padded candidate, base and reason are trimmed and the revoke lands");
}

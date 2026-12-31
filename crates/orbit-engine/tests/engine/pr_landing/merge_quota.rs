//! A local quota refusal discharges only the mutation the guard stopped.

use orbit_common::PrivateVcsFailureClass;
use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore, GithubResourceStatus};
use orbit_types::workflow::activity_job::V2AuditEventKind;
use orbit_types::workflow::{
    DeliveryRefusal, HeldFailure, HeldStepCause, PR_COMPLETION_MUTATION_STARTED_EVENT,
    PR_COMPLETION_MUTATION_UNSENT_EVENT, PrCompletionMutationUnsent, UNMET_CRITERIA_HELD_EVENT,
    UNMET_CRITERIA_MET_BY_PIPELINE_EVENT, UNMET_CRITERIA_REPORTED_EVENT,
    pr_completion_has_mutation_provenance,
};

use super::owed_evidence::{bubblewrap_coverage, notes, seed_bubblewrap_report};
use super::*;

/// Core calls left when the merge is requested: exactly the delivery reserve.
const RESERVE_AFTER_POLL: u64 = 100;

/// Named by the job input and owned by another run: no part of the delivery.
const JOB_ONLY_TASK: &str = "ORB-JOB-ONLY";

/// The delivery's second task, so that a binding covers the whole set.
const PEER_TASK: &str = "ORB-PEER";

#[derive(Clone, Copy)]
enum PrList {
    Owner,
    OwnerAfterRecovery,
    Claimed,
    ClaimedAfterRecovery,
    OtherFailure,
    /// The step names a task that another run owns.
    ForeignTask,
}

/// The run has not settled when its job returns, so a held run's comment is
/// finalization's to write.
fn assert_no_hold_comment(comments: &[TaskComment]) {
    assert!(
        comments
            .iter()
            .all(|c| !c.message.contains("is held") && !c.message.contains("resume")),
        "{comments:?}"
    );
}

/// Add an in-progress task that job run `run_id` owns.
fn seed_task(host: &DeliveryHost, id: &str, run_id: &str) {
    let mut seeded = task(TaskStatus::InProgress);
    seeded.id = id.to_string();
    seeded.job_run_id = Some(run_id.to_string());
    locked(&host.tasks).insert(id.to_string(), seeded);
}

/// The idempotency keys of the comments whose message contains `text`.
fn operation_ids<'a>(comments: &'a [TaskComment], text: &str) -> Vec<Option<&'a str>> {
    comments
        .iter()
        .filter(|c| c.message.contains(text))
        .map(|c| c.operation_id.as_deref())
        .collect()
}

/// The `pr_open` quota-hold boundary: the step finishes `held`, no hold comment
/// precedes run settlement, the quota lookup comment has its own idempotency
/// key, and only the delivery's validated tasks are bound.
#[test]
fn local_graphql_pr_list_refusal_holds_the_owner_run() {
    isolated(
        "merge_quota::local_graphql_pr_list_refusal_holds_the_owner_run",
        |sandbox| {
            for case in [
                PrList::Owner,
                PrList::OwnerAfterRecovery,
                PrList::Claimed,
                PrList::ClaimedAfterRecovery,
                PrList::OtherFailure,
                PrList::ForeignTask,
            ] {
                let (fx, host) = fx_host(sandbox);
                seed_task(&host, PEER_TASK, RUN_ID);
                seed_task(&host, JOB_ONLY_TASK, "jrun-other");
                let now = u64::try_from(Utc::now().timestamp()).unwrap();
                let reset = now + 300;
                let store = GithubQuotaStore::new(fx.forge.join("graphql-quota"));
                let exhaust = {
                    let store = store.clone();
                    move || {
                        store.record_throttle(
                            &GithubQuotaPolicy::default(),
                            &github_quota::inherited_account_key(&orbit_common::Env::capture()),
                            github_quota::RESOURCE_GRAPHQL,
                            &orbit_common::ProviderReadThrottle {
                                reset_epoch_seconds: Some(reset),
                                ..Default::default()
                            },
                            now,
                        );
                    }
                };
                let list_failure = fx.forge.join("pr-list-failure");
                match case {
                    PrList::Owner | PrList::Claimed | PrList::ForeignTask => exhaust(),
                    PrList::OtherFailure => {
                        fx.write_forge("pr-list-failure", "HTTP 403: forbidden");
                    }
                    // The first lookup fails for another reason; the quota
                    // runs out while step recovery works.
                    PrList::OwnerAfterRecovery | PrList::ClaimedAfterRecovery => {
                        fx.write_forge("pr-list-failure", "HTTP 403: forbidden");
                        *locked(&host.before_scripted) = Some((
                            "test_recovery",
                            Box::new(move || {
                                std::fs::remove_file(list_failure).unwrap();
                                exhaust();
                            }),
                        ));
                    }
                }
                host.script("setup", json!({"workspace_path": fx.repo}));
                host.script("test_recovery", json!({"recovered": true}));
                host.script("test_failure", json!({}));
                host.script(
                    "test_final_decision",
                    json!({
                        "decision": "escalate", "fault": "implementer", "fault_evidence": "fixture",
                        "diagnosis": "agent was called", "human_action": "inspect"
                    }),
                );
                let mut input = fx.open_input(&fx.candidate, &fx.base_sha);
                input["completed_task_ids"] = match case {
                    PrList::ForeignTask => json!([TASK_ID, JOB_ONLY_TASK]),
                    _ => json!([TASK_ID, PEER_TASK]),
                };
                let recovery = matches!(
                    case,
                    PrList::OwnerAfterRecovery | PrList::ClaimedAfterRecovery
                );
                let mut asset = json!({
                "schemaVersion":2,"kind":"Job","metadata":{"name":"quota_fixture"},
                "spec":{"state":"enabled","kind":"workflow","steps":[
                    {"id":"setup","spec":{"type":"deterministic","action":"setup","config":{}}},
                    {"id":"pr_open", "default_input":input,
                     "spec":{"type":"deterministic","action":"pr_open","config":{}}}
                ]}});
                if recovery {
                    asset["spec"]["steps"][1]["recovery_activity"] = json!("test_recovery");
                }
                let mut job = load_job_asset(&asset.to_string()).unwrap().spec;
                let activity = |action: &str| {
                    load_activity_asset(
                        &json!({
                            "schemaVersion":2,"kind":"Activity","metadata":{"name":action},
                            "spec":{"type":"deterministic","description":"fixture",
                                "action":action,"config":{}}
                        })
                        .to_string(),
                    )
                    .unwrap()
                    .spec
                };
                job.final_recovery_activity = Some("test_final_decision".into());
                job.resolved_final_recovery_activity = Some(activity("test_final_decision"));
                job.failure_activity = Some("test_failure".into());
                job.resolved_failure_activity = Some(activity("test_failure"));
                if recovery {
                    job.steps[1].resolved_recovery_activity = Some(activity("test_recovery"));
                }
                let audit = tempfile::tempdir().unwrap();
                let (writer, _, _) = build_writer_and_sinks(audit.path(), RUN_ID);
                let claimed = matches!(case, PrList::Claimed | PrList::ClaimedAfterRecovery);
                let result =
                    github_quota::with_scoped_guard(store, GithubQuotaPolicy::default(), || {
                        execute_job_with_resume(
                            &job,
                            // The job names another task than the step delivers.
                            json!({"task_ids":[JOB_ONLY_TASK],"claimed":claimed}),
                            RUN_ID,
                            writer.clone(),
                            &host,
                            None,
                        )
                    });
                let events = writer.events_snapshot().expect("persisted audit events");
                let pr_open_finished: Vec<_> = events
                    .iter()
                    .filter_map(|event| match &event.kind {
                        orbit_types::workflow::activity_job::V2AuditEventKind::StepFinished {
                            step_id,
                            outcome,
                            error_code,
                            error_message,
                            ..
                        } if step_id == "pr_open" => Some((
                            outcome.as_str(),
                            error_code.as_deref(),
                            error_message.as_deref(),
                        )),
                        _ => None,
                    })
                    .collect();
                assert_eq!(pr_open_finished.len(), 1, "{pr_open_finished:?}");
                let (step_outcome, step_error_code, step_error_message) = pr_open_finished[0];
                let pr_open_post_recovery: Vec<_> = events
                    .iter()
                    .filter_map(|event| match &event.kind {
                        V2AuditEventKind::StepPostRecoveryAttempt {
                            step_id,
                            outcome,
                            error_message,
                            ..
                        } if step_id == "pr_open" => {
                            Some((outcome.as_str(), error_message.as_deref()))
                        }
                        _ => None,
                    })
                    .collect();
                assert!(!fx.forge_calls().iter().any(|call| call == "pr create"));
                let ran = |action: &str| locked(&host.scripted_inputs).contains_key(action);
                // Quota lookup and generic handoff comments per delivery task.
                let (quota_comments, generic_comments) = match case {
                    PrList::Owner | PrList::Claimed => (1, 0),
                    PrList::OwnerAfterRecovery | PrList::ClaimedAfterRecovery => (1, 1),
                    PrList::OtherFailure => (0, 1),
                    PrList::ForeignTask => (0, 0),
                };
                for task_id in [TASK_ID, PEER_TASK] {
                    let comments = host.comments(task_id);
                    // The run has not settled, whichever way the step ended.
                    assert_no_hold_comment(&comments);
                    let quota = operation_ids(&comments, "Pull request lookup was refused locally");
                    let generic = operation_ids(&comments, "handoff failed");
                    assert_eq!(quota.len(), quota_comments, "{task_id}: {comments:?}");
                    assert_eq!(generic.len(), generic_comments, "{task_id}: {comments:?}");
                    // A shared key would let one comment suppress the other.
                    assert!(
                        quota.iter().all(|id| id.is_some() && !generic.contains(id)),
                        "{task_id}: {comments:?}"
                    );
                }
                assert!(host.comments(JOB_ONLY_TASK).is_empty(), "{result:?}");
                let comments = host.comments(TASK_ID);
                match case {
                    PrList::Owner | PrList::OwnerAfterRecovery => {
                        let Err(
                            error @ DispatchError::DeliveryRefused {
                                action,
                                refusal,
                                cause,
                                ..
                            },
                        ) = &result
                        else {
                            panic!("expected a held run: {result:?}");
                        };
                        assert_eq!(action, "pr_open");
                        let message = error.to_string();
                        // What finalization reads to end the run `held`.
                        assert_eq!(
                            HeldFailure::of_local(Some(refusal.error_code()), Some(&message)),
                            Some(HeldFailure::DeliveryRefused(
                                DeliveryRefusal::ForgeObservationUnavailable
                            )),
                            "{message}"
                        );
                        assert_eq!(
                            *cause,
                            Some(HeldStepCause::PrOpenGraphqlQuota {
                                reset_epoch_seconds: reset,
                                delivery_task_ids: vec![TASK_ID.to_string(), PEER_TASK.to_string()],
                            })
                        );
                        let reset =
                            chrono::DateTime::from_timestamp(i64::try_from(reset).unwrap(), 0)
                                .unwrap()
                                .to_rfc3339();
                        assert!(message.contains(&reset), "{message}");
                        assert!(
                            message.contains(&format!("orbit job resume {RUN_ID}")),
                            "{message}"
                        );
                        assert_eq!(step_outcome, "held");
                        assert_eq!(
                            step_error_code,
                            Some(DeliveryRefusal::ForgeObservationUnavailable.error_code())
                        );
                        let step_message = step_error_message.expect("held StepFinished message");
                        assert_eq!(step_message, message);
                        assert!(step_message.contains(&reset), "{step_message}");
                        assert!(
                            step_message.contains(&format!("orbit job resume {RUN_ID}")),
                            "{step_message}"
                        );
                        if recovery {
                            assert_eq!(pr_open_post_recovery.len(), 1, "{pr_open_post_recovery:?}");
                            let (post_outcome, post_message) = pr_open_post_recovery[0];
                            assert_eq!(post_outcome, "held");
                            let post_message = post_message.expect("held post-recovery message");
                            assert!(post_message.contains("pr_open"), "{post_message}");
                            assert!(message.contains("post-recovery attempt held"), "{message}");
                            assert!(
                                step_message.contains("post-recovery attempt held"),
                                "{step_message}"
                            );
                            assert!(
                                message.contains("original error before recovery:"),
                                "{message}"
                            );
                            assert!(message.contains("HTTP 403: forbidden"), "{message}");
                        } else {
                            assert!(
                                pr_open_post_recovery.is_empty(),
                                "{pr_open_post_recovery:?}"
                            );
                        }
                        assert!(!ran("applied_final_recovery"));
                        assert!(!ran("test_final_decision"));
                        assert!(!ran("test_failure"));
                        assert_eq!(ran("test_recovery"), recovery);
                        assert_eq!(host.status(TASK_ID), TaskStatus::InProgress);
                        assert!(
                            comments.iter().any(|c| {
                                c.message
                                    .contains("Pull request lookup was refused locally")
                                    && c.message.contains(&reset)
                                    && c.message
                                        .contains(&format!("orbit run show {RUN_ID} --json"))
                            }),
                            "{comments:?}"
                        );
                    }
                    PrList::Claimed => {
                        let Err(
                            error @ DispatchError::PrOpenGraphqlQuota {
                                reset_epoch_seconds,
                                ..
                            },
                        ) = &result
                        else {
                            panic!("expected typed quota refusal: {result:?}");
                        };
                        assert_eq!(*reset_epoch_seconds, reset);
                        assert_eq!(step_outcome, "error");
                        assert_eq!(step_error_code, Some("pipeline_step_failed"));
                        assert_eq!(step_error_message, Some(error.to_string().as_str()));
                        assert_eq!(
                            host.scripted_input("applied_final_recovery")["decision"],
                            "escalate",
                            "claimed leaf is judged by its owner"
                        );
                        assert!(ran("test_final_decision"));
                        assert!(ran("test_failure"));
                        assert!(
                            pr_open_post_recovery.is_empty(),
                            "{pr_open_post_recovery:?}"
                        );
                    }
                    PrList::ClaimedAfterRecovery => {
                        // A claimed leaf keeps the ordinary error outcome:
                        // its owner settles the quota refusal.
                        assert_eq!(pr_open_post_recovery.len(), 1, "{pr_open_post_recovery:?}");
                        let (post_outcome, post_message) = pr_open_post_recovery[0];
                        assert_eq!(post_outcome, "error");
                        let post_message = post_message.expect("post-recovery error message");
                        assert!(post_message.contains("pr_open"), "{post_message}");
                        let Err(error @ DispatchError::JobExecution(_)) = &result else {
                            panic!("expected claimed post-recovery failure: {result:?}");
                        };
                        let message = error.to_string();
                        assert!(message.contains("post-recovery attempt error"), "{message}");
                        assert!(
                            message.contains("original error before recovery:"),
                            "{message}"
                        );
                        assert_eq!(step_outcome, "error");
                        assert_eq!(step_error_code, Some("pipeline_step_failed"));
                        let step_message = step_error_message.expect("StepFinished message");
                        assert!(
                            step_message.contains("post-recovery attempt error"),
                            "{step_message}"
                        );
                        assert_eq!(
                            host.scripted_input("applied_final_recovery")["decision"],
                            "escalate",
                            "claimed leaf is judged by its owner"
                        );
                        assert!(ran("test_recovery"));
                        assert!(ran("test_final_decision"));
                        assert!(ran("test_failure"));
                    }
                    PrList::OtherFailure => {
                        assert!(
                            matches!(
                                &result,
                                Err(DispatchError::DeterministicActionFailed { action, .. })
                                    if action == "pr_open"
                            ),
                            "{result:?}"
                        );
                        assert!(ran("test_final_decision"));
                        assert!(ran("test_failure"));
                    }
                    // Handoff admission refuses before the lookup, so no hold
                    // can bind the other run's task.
                    PrList::ForeignTask => {
                        let Err(DispatchError::DeterministicActionFailed {
                            action, message, ..
                        }) = &result
                        else {
                            panic!("expected an admission refusal: {result:?}");
                        };
                        assert_eq!(action, "pr_open");
                        assert!(message.contains(JOB_ONLY_TASK), "{message}");
                        assert_eq!(step_outcome, "error");
                    }
                }
            }
        },
    );
}

#[test]
fn optional_pr_open_quota_refusal_holds_the_run_only_when_the_join_stops_it() {
    isolated(
        "merge_quota::optional_pr_open_quota_refusal_holds_the_run_only_when_the_join_stops_it",
        |sandbox| {
            // Branch threads see only the process-wide guard, as in production.
            // This isolated child runs no other test.
            let env = orbit_common::Env::capture();
            github_quota::enable_host_guard(&env);
            let store = GithubQuotaStore::in_data_root(&env).expect("data root");
            let now = u64::try_from(Utc::now().timestamp()).unwrap();
            let reset = now + 300;
            store.record_throttle(
                &GithubQuotaPolicy::default(),
                &github_quota::inherited_account_key(&env),
                github_quota::RESOURCE_GRAPHQL,
                &orbit_common::ProviderReadThrottle {
                    reset_epoch_seconds: Some(reset),
                    ..Default::default()
                },
                now,
            );
            let reset = chrono::DateTime::from_timestamp(i64::try_from(reset).unwrap(), 0)
                .unwrap()
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            // The lookup refusal and the run hold write UTC differently.
            let reset = reset.trim_end_matches('Z');
            let resume = format!("orbit job resume {RUN_ID}");

            for sibling_succeeds in [true, false] {
                let (fx, host) = fx_host(sandbox);
                if sibling_succeeds {
                    host.script("sibling", json!({}));
                } else {
                    host.fail("sibling", "sibling failed");
                }
                let asset = json!({
                "schemaVersion":2,"kind":"Job","metadata":{"name":"optional_quota_fixture"},
                "spec":{"state":"enabled","kind":"workflow","steps":[
                    {"id":"handoff", "parallel":{"join":{"mode":"any"},"branches":[
                        {"id":"pr_open",
                         "default_input":fx.open_input(&fx.candidate, &fx.base_sha),
                         "spec":{"type":"deterministic","action":"pr_open","config":{}}},
                        {"id":"sibling",
                         "spec":{"type":"deterministic","action":"sibling","config":{}}}
                    ]}}
                ]}});
                let job = load_job_asset(&asset.to_string()).unwrap().spec;
                let audit = tempfile::tempdir().unwrap();
                let (writer, _, _) = build_writer_and_sinks(audit.path(), RUN_ID);
                let result = execute_job_with_resume(
                    &job,
                    json!({"task_ids":[TASK_ID]}),
                    RUN_ID,
                    writer.clone(),
                    &host,
                    None,
                );
                let events = writer.events_snapshot().expect("persisted audit events");
                let finished = |id: &str| {
                    events
                        .iter()
                        .find_map(|event| {
                            match &event.kind {
                            orbit_types::workflow::activity_job::V2AuditEventKind::StepFinished {
                                step_id,
                                outcome,
                                error_code,
                                error_message,
                                ..
                            } if step_id == id => Some((
                                outcome.clone(),
                                error_code.clone(),
                                error_message.clone().unwrap_or_default(),
                            )),
                            _ => None,
                        }
                        })
                        .unwrap_or_else(|| panic!("`{id}` finished: {events:?}"))
                };

                let (outcome, code, message) = finished("pr_open");
                assert_eq!(outcome, "error", "{message}");
                assert_eq!(code.as_deref(), Some("pipeline_step_failed"), "{message}");
                assert!(message.contains(reset), "{message}");
                assert!(!message.contains("is held"), "{message}");
                assert!(!message.contains("orbit job resume"), "{message}");

                let comments = host.comments(TASK_ID);
                assert!(
                    comments.iter().any(|c| {
                        c.message
                            .contains("Pull request lookup was refused locally")
                            && c.message.contains(reset)
                            && !c.message.contains("is held")
                            && !c.message.contains("resume")
                    }),
                    "{comments:?}"
                );

                assert_no_hold_comment(&comments);

                if sibling_succeeds {
                    assert!(
                        result.as_ref().is_ok_and(|outcome| outcome.success),
                        "{result:?}"
                    );
                    assert_eq!(finished("handoff").0, "success");
                    continue;
                }
                let Err(
                    error @ DispatchError::DeliveryRefused {
                        action, refusal, ..
                    },
                ) = &result
                else {
                    panic!("expected a held run: {result:?}");
                };
                assert_eq!(action, "pr_open");
                assert_eq!(*refusal, DeliveryRefusal::ForgeObservationUnavailable);
                let held = error.to_string();
                assert!(held.contains(reset), "{held}");
                assert!(held.contains(&resume), "{held}");
                assert_eq!(
                    finished("handoff"),
                    (
                        "held".to_string(),
                        Some(refusal.error_code().to_string()),
                        held
                    )
                );
            }
        },
    );
}

#[test]
fn nested_recovery_quota_error_can_be_masked_by_any_join() {
    nested_recovery_quota(
        "merge_quota::nested_recovery_quota_error_can_be_masked_by_any_join",
        true,
    );
}

#[test]
fn nested_recovery_quota_error_holds_when_any_join_propagates_it() {
    nested_recovery_quota(
        "merge_quota::nested_recovery_quota_error_holds_when_any_join_propagates_it",
        false,
    );
}

fn nested_recovery_quota(test: &str, sibling_succeeds: bool) {
    isolated(test, |sandbox| {
        let env = orbit_common::Env::capture();
        github_quota::enable_host_guard(&env);
        let store = GithubQuotaStore::in_data_root(&env).expect("data root");
        let now = u64::try_from(Utc::now().timestamp()).unwrap();
        let reset = now + 300;
        let reset_text = chrono::DateTime::from_timestamp(i64::try_from(reset).unwrap(), 0)
            .unwrap()
            .to_rfc3339();
        let (fx, host) = fx_host(sandbox);
        fx.write_forge("pr-list-failure", "HTTP 403: forbidden");
        let list_failure = fx.forge.join("pr-list-failure");
        *locked(&host.before_scripted) = Some((
            "test_recovery",
            Box::new(move || {
                std::fs::remove_file(list_failure).unwrap();
                store.record_throttle(
                    &GithubQuotaPolicy::default(),
                    &github_quota::inherited_account_key(&env),
                    github_quota::RESOURCE_GRAPHQL,
                    &orbit_common::ProviderReadThrottle {
                        reset_epoch_seconds: Some(reset),
                        ..Default::default()
                    },
                    now,
                );
            }),
        ));
        host.script("test_recovery", json!({"recovered": true}));
        if sibling_succeeds {
            host.script("sibling", json!({}));
        } else {
            host.fail("sibling", "sibling failed");
        }
        let asset = json!({
        "schemaVersion":2,"kind":"Job","metadata":{"name":"nested_recovery_quota"},
        "spec":{"state":"enabled","kind":"workflow","steps":[
            {"id":"handoff", "parallel":{"join":{"mode":"any"},"branches":[
                {"id":"pr_open", "recovery_activity":"test_recovery",
                 "default_input":fx.open_input(&fx.candidate, &fx.base_sha),
                 "spec":{"type":"deterministic","action":"pr_open","config":{}}},
                {"id":"sibling", "spec":{"type":"deterministic","action":"sibling","config":{}}}
            ]}}
        ]}});
        let mut job = load_job_asset(&asset.to_string()).unwrap().spec;
        let JobV2StepBody::Parallel { parallel } = &mut job.steps[0].body else {
            panic!("parallel fixture")
        };
        parallel.branches[0].resolved_recovery_activity = Some(
            load_activity_asset(
                &json!({
                    "schemaVersion":2,"kind":"Activity","metadata":{"name":"test_recovery"},
                    "spec":{"type":"deterministic","description":"fixture",
                        "action":"test_recovery","config":{}}
                })
                .to_string(),
            )
            .unwrap()
            .spec,
        );
        let audit = tempfile::tempdir().unwrap();
        let (writer, _, _) = build_writer_and_sinks(audit.path(), RUN_ID);
        let result = execute_job_with_resume(
            &job,
            json!({"task_ids":[TASK_ID]}),
            RUN_ID,
            writer.clone(),
            &host,
            None,
        );
        let events = writer.events_snapshot().expect("persisted audit events");
        let post = events
            .iter()
            .find_map(|event| match &event.kind {
                V2AuditEventKind::StepPostRecoveryAttempt {
                    step_id,
                    outcome,
                    error_message,
                    ..
                } if step_id == "pr_open" => Some((outcome, error_message)),
                _ => None,
            })
            .expect("post-recovery attempt");
        assert_eq!(post.0, "error");
        let diagnostic = post.1.as_deref().expect("quota diagnostic");
        assert!(
            diagnostic.contains("pr_open") && diagnostic.contains("quota"),
            "{diagnostic}"
        );
        let branch = events
            .iter()
            .find_map(|event| match &event.kind {
                V2AuditEventKind::StepFinished {
                    step_id,
                    outcome,
                    error_message,
                    ..
                } if step_id == "pr_open" => Some((outcome, error_message)),
                _ => None,
            })
            .expect("branch finished");
        assert_eq!(branch.0, "error");
        let message = branch.1.as_deref().expect("branch diagnostic");
        assert!(
            message.contains("post-recovery attempt error") && message.contains("quota"),
            "{message}"
        );
        let comments = host.comments(TASK_ID);
        assert!(
            comments
                .iter()
                .any(|c| c.message.contains("handoff failed")),
            "{comments:?}"
        );
        assert!(
            comments.iter().any(|c| {
                c.message
                    .contains("Pull request lookup was refused locally")
                    && c.message.contains(&reset_text)
                    && c.message
                        .contains(&format!("orbit run show {RUN_ID} --json"))
                    && !c.message.contains("is held")
                    && !c.message.contains("resume")
            }),
            "{comments:?}"
        );
        if sibling_succeeds {
            assert!(
                result.as_ref().is_ok_and(|outcome| outcome.success),
                "{result:?}"
            );
            assert!(locked(&host.scripted_inputs).contains_key("test_recovery"));
            assert!(!message.contains("attempt held"), "{message}");
            assert_no_hold_comment(&comments);
        } else {
            let Err(
                error @ DispatchError::DeliveryRefused {
                    refusal: DeliveryRefusal::ForgeObservationUnavailable,
                    ..
                },
            ) = result
            else {
                panic!("expected held run: {result:?}")
            };
            let held = error.to_string();
            assert!(
                held.contains(&reset_text) && held.contains(&format!("orbit job resume {RUN_ID}")),
                "{held}"
            );
            assert_no_hold_comment(&comments);
            assert!(
                events.iter().any(|event| matches!(
                    &event.kind,
                    V2AuditEventKind::StepFinished { step_id, outcome, .. }
                        if step_id == "handoff" && outcome == "held"
                )),
                "{events:?}"
            );
        }
    });
}

#[test]
fn resumed_pr_open_quota_lookup_comment_tracks_executing_run() {
    isolated(
        "merge_quota::resumed_pr_open_quota_lookup_comment_tracks_executing_run",
        |sandbox| {
            let env = orbit_common::Env::capture();
            github_quota::enable_host_guard(&env);
            let store = GithubQuotaStore::in_data_root(&env).expect("data root");
            let now = u64::try_from(Utc::now().timestamp()).unwrap();
            let reset = now + 300;
            let reset_text = chrono::DateTime::from_timestamp(i64::try_from(reset).unwrap(), 0)
                .unwrap()
                .to_rfc3339();
            let (fx, host) = fx_host(sandbox);
            let worktree_run_id = RUN_ID;
            let executing_run_id = "jrun-exec-quota";
            host.record_run_state(worktree_run_id, orbit_types::workflow::JobRunState::Running);
            host.record_run_state(
                executing_run_id,
                orbit_types::workflow::JobRunState::Running,
            );
            let open_input = fx.open_input(&fx.candidate, &fx.base_sha);
            assert_eq!(open_input["job_run_id"], worktree_run_id);

            // Seed an earlier attempt on the worktree owner run with both an
            // ordinary lookup failure and a quota lookup refusal.
            fx.write_forge("pr-list-failure", "HTTP 403: forbidden");
            let owner_input = {
                let mut input = open_input.clone();
                input["run_id"] = json!(worktree_run_id);
                input
            };
            let error = execute_deterministic_action(
                &host,
                "pr_open",
                &json!({}),
                &owner_input,
                false,
                &HashMap::new(),
                None,
            )
            .unwrap_err();
            assert!(error.to_string().contains("HTTP 403"), "{error}");
            let list_failure = fx.forge.join("pr-list-failure");
            std::fs::remove_file(&list_failure).unwrap();
            let owner_store = GithubQuotaStore::new(fx.forge.join("owner-graphql-quota"));
            owner_store.record_throttle(
                &GithubQuotaPolicy::default(),
                &github_quota::inherited_account_key(&env),
                github_quota::RESOURCE_GRAPHQL,
                &orbit_common::ProviderReadThrottle {
                    reset_epoch_seconds: Some(reset),
                    ..Default::default()
                },
                now,
            );
            let error =
                github_quota::with_scoped_guard(owner_store, GithubQuotaPolicy::default(), || {
                    execute_deterministic_action(
                        &host,
                        "pr_open",
                        &json!({}),
                        &owner_input,
                        false,
                        &HashMap::new(),
                        None,
                    )
                })
                .unwrap_err();
            assert_eq!(
                error.private_vcs_failure().map(|failure| failure.class),
                Some(PrivateVcsFailureClass::LocalGraphqlPrListQuotaRefused),
                "{error}"
            );
            host.record_run_state(worktree_run_id, orbit_types::workflow::JobRunState::Failed);

            // On the resumed run, the host guard starts clear so the first
            // lookup hits the ordinary provider error, then step recovery
            // triggers quota exhaustion with a new reset.
            let fresh_reset = now + 600;
            let fresh_reset_text =
                chrono::DateTime::from_timestamp(i64::try_from(fresh_reset).unwrap(), 0)
                    .unwrap()
                    .to_rfc3339();
            fx.write_forge("pr-list-failure", "HTTP 403: forbidden");
            let list_failure_hook = list_failure.clone();
            let store_hook = store.clone();
            let env_hook = env.clone();
            *locked(&host.before_scripted) = Some((
                "test_recovery",
                Box::new(move || {
                    std::fs::remove_file(list_failure_hook).unwrap();
                    store_hook.record_throttle(
                        &GithubQuotaPolicy::default(),
                        &github_quota::inherited_account_key(&env_hook),
                        github_quota::RESOURCE_GRAPHQL,
                        &orbit_common::ProviderReadThrottle {
                            reset_epoch_seconds: Some(fresh_reset),
                            ..Default::default()
                        },
                        now,
                    );
                }),
            ));
            host.script("test_recovery", json!({"recovered": true}));
            host.script("sibling", json!({}));
            let asset = json!({
            "schemaVersion":2,"kind":"Job","metadata":{"name":"resumed_recovery_quota"},
            "spec":{"state":"enabled","kind":"workflow","steps":[
                {"id":"handoff", "parallel":{"join":{"mode":"any"},"branches":[
                    {"id":"pr_open", "recovery_activity":"test_recovery",
                     "default_input":open_input,
                     "spec":{"type":"deterministic","action":"pr_open","config":{}}},
                    {"id":"sibling", "spec":{"type":"deterministic","action":"sibling","config":{}}}
                ]}}
            ]}});
            let mut job = load_job_asset(&asset.to_string()).unwrap().spec;
            let JobV2StepBody::Parallel { parallel } = &mut job.steps[0].body else {
                panic!("parallel fixture")
            };
            parallel.branches[0].resolved_recovery_activity = Some(
                load_activity_asset(
                    &json!({
                        "schemaVersion":2,"kind":"Activity","metadata":{"name":"test_recovery"},
                        "spec":{"type":"deterministic","description":"fixture",
                            "action":"test_recovery","config":{}}
                    })
                    .to_string(),
                )
                .unwrap()
                .spec,
            );
            let audit = tempfile::tempdir().unwrap();
            let (writer, _, _) = build_writer_and_sinks(audit.path(), executing_run_id);
            let result = execute_job_with_resume(
                &job,
                json!({"task_ids":[TASK_ID]}),
                executing_run_id,
                writer,
                &host,
                None,
            );
            assert!(
                result.as_ref().is_ok_and(|outcome| outcome.success),
                "{result:?}"
            );
            assert!(locked(&host.scripted_inputs).contains_key("test_recovery"));

            let resumed_cmd = format!("orbit run show {executing_run_id} --json");
            let owner_cmd = format!("orbit run show {worktree_run_id} --json");
            fn quota_comments<'a>(comments: &'a [TaskComment], cmd: &str) -> Vec<&'a TaskComment> {
                comments
                    .iter()
                    .filter(|c| {
                        c.message
                            .contains("Pull request lookup was refused locally")
                            && c.message.contains(cmd)
                    })
                    .collect()
            }
            let comments = host.comments(TASK_ID);
            let owner_quota = quota_comments(&comments, &owner_cmd);
            assert_eq!(owner_quota.len(), 1, "{comments:?}");
            assert!(owner_quota[0].message.contains(&reset_text), "{comments:?}");
            let resumed_quota = quota_comments(&comments, &resumed_cmd);
            assert_eq!(resumed_quota.len(), 1, "{comments:?}");
            let message = &resumed_quota[0].message;
            assert!(message.contains(&fresh_reset_text), "{message}");
            assert!(!message.contains(&owner_cmd), "{message}");
            assert!(
                !message.contains("is held") && !message.contains("resume"),
                "{message}"
            );

            // Replaying the same refusal on the resumed attempt does not
            // duplicate its lookup-refusal comment.
            let replay_input = {
                let mut input = open_input;
                input["run_id"] = json!(executing_run_id);
                input
            };
            let error = execute_deterministic_action(
                &host,
                "pr_open",
                &json!({}),
                &replay_input,
                false,
                &HashMap::new(),
                None,
            )
            .unwrap_err();
            assert_eq!(
                error.private_vcs_failure().map(|failure| failure.class),
                Some(PrivateVcsFailureClass::LocalGraphqlPrListQuotaRefused),
                "{error}"
            );
            let comments_after_replay = host.comments(TASK_ID);
            assert_eq!(
                quota_comments(&comments_after_replay, &resumed_cmd).len(),
                1,
                "{comments_after_replay:?}"
            );
            assert_eq!(
                quota_comments(&comments_after_replay, &owner_cmd).len(),
                1,
                "{comments_after_replay:?}"
            );
        },
    );
}

#[test]
fn local_merge_quota_holds_and_reobserves_before_resending() {
    isolated(
        "merge_quota::local_merge_quota_holds_and_reobserves_before_resending",
        |sandbox| {
            for moved in [false, true] {
                let (fx, host) = fx_host(sandbox);
                open_for_completion(&fx, &host);
                fx.script_lines("required-checks-outcomes", &["success"]);
                let now = u64::try_from(Utc::now().timestamp()).unwrap();
                let reset = now + 300;
                let input = fx.complete_input();
                quota_capacity(&fx, reset, 4000, 4000);
                let store = GithubQuotaStore::new(fx.forge.join("quota-held"));
                refuse_next_merge(
                    &host,
                    store.clone(),
                    github_quota::RESOURCE_CORE,
                    now,
                    reset,
                );
                let error = complete_at(&host, &input, now, store).unwrap_err();
                let failure = error
                    .private_vcs_failure()
                    .unwrap_or_else(|| panic!("{error}"));
                let quota = failure
                    .read_throttle
                    .as_ref()
                    .unwrap()
                    .local_core_hold
                    .as_ref()
                    .unwrap();
                assert_eq!(quota.reset_epoch_seconds, reset);
                assert_eq!(quota.fallback, Some(DeliveryRefusal::MergeQuotaUnsent));
                assert!(failure.message.contains("`core`"), "{error}");
                assert!(
                    failure.message.contains(
                        &chrono::DateTime::from_timestamp(i64::try_from(reset).unwrap(), 0)
                            .unwrap()
                            .to_rfc3339()
                    )
                );
                let history = host.history(TASK_ID);
                assert!(!pr_completion_has_mutation_provenance(&history));
                let proof = unsent_proof(&history);
                assert_eq!(proof.pr_number, PR_NUMBER);
                assert_eq!(proof.quota(), Some((github_quota::RESOURCE_CORE, reset)));
                assert_held_candidate(&fx, &host);
                let reads = fx.status_reads();
                let checks = fx.forge_state("required-checks-reads").unwrap();

                // A clean quota record cannot accelerate the durable reset.
                assert_quota_hold(
                    complete_at(
                        &host,
                        &input,
                        reset - 1,
                        GithubQuotaStore::new(fx.forge.join("quota-early")),
                    )
                    .unwrap_err(),
                    github_quota::RESOURCE_CORE,
                );
                assert_held_candidate(&fx, &host);
                assert_eq!(fx.status_reads(), reads);

                // The next quota window can also be exhausted. Exercise the real
                // admission store with this window's probe answer.
                quota_capacity(&fx, reset + 300, 0, 4000);
                assert_quota_hold(
                    complete_at(
                        &host,
                        &input,
                        reset,
                        GithubQuotaStore::new(fx.forge.join("quota-still-exhausted")),
                    )
                    .unwrap_err(),
                    github_quota::RESOURCE_CORE,
                );
                assert_held_candidate(&fx, &host);
                assert_eq!(fx.status_reads(), reads);

                quota_capacity(&fx, reset + 600, 4000, 4000);
                if moved {
                    fx.commit("unreviewed.txt", "a different head");
                }
                let result = complete_at(
                    &host,
                    &input,
                    reset + 301,
                    GithubQuotaStore::new(fx.forge.join("quota-restored")),
                );
                assert!(fx.status_reads() > reads, "completion reobserved the PR");
                if moved {
                    let error = result.unwrap_err();
                    assert!(error.to_string().contains("head"), "{error}");
                    assert!(fx.merge_requests().is_empty());
                    assert!(!pr_completion_has_mutation_provenance(
                        &host.history(TASK_ID)
                    ));
                    assert_eq!(host.status(TASK_ID), TaskStatus::Review);
                } else {
                    let result = result.unwrap();
                    assert_eq!(result["merge"]["reviewed_head_sha"], fx.candidate);
                    assert_eq!(result["merge"]["merged"], true);
                    assert_ne!(
                        fx.forge_state("required-checks-reads").as_deref(),
                        Some(checks.as_str())
                    );
                    assert_eq!(fx.merge_requests(), squash(&fx.candidate));
                    assert_eq!(host.status(TASK_ID), TaskStatus::Done);
                    assert!(pr_completion_has_mutation_provenance(
                        &host.history(TASK_ID)
                    ));
                }
            }
        },
    );
}

/// The Core merge request may spend the Core delivery reserve. Ordinary Core
/// polling may not; GraphQL status polls follow their independent policy.
#[test]
fn merge_spends_the_delivery_reserve_that_polling_reads_may_not() {
    isolated(
        "merge_quota::merge_spends_the_delivery_reserve_that_polling_reads_may_not",
        |sandbox| {
            let (fx, host) = fx_host(sandbox);
            open_for_completion(&fx, &host);
            fx.script_lines("required-checks-outcomes", &["success"]);
            let now = u64::try_from(Utc::now().timestamp()).unwrap();
            let reset = now + 300;
            quota_capacity(&fx, reset, RESERVE_AFTER_POLL, RESERVE_AFTER_POLL);
            let store = GithubQuotaStore::new(fx.forge.join("quota-reserve"));
            let result = complete_at(&host, &fx.complete_input(), now, store.clone()).unwrap();
            assert_eq!(result["merge"]["merged"], true, "{result}");
            assert_eq!(fx.merge_requests(), squash(&fx.candidate));
            let account = github_quota::inherited_account_key(&orbit_common::Env::capture());
            let core = store
                .status(&GithubQuotaPolicy::default(), &account, now)
                .resources
                .into_iter()
                .find(|resource| resource.resource == github_quota::RESOURCE_CORE)
                .unwrap();
            // Rules and classic protection for the verdict, again just before
            // the merge, and the merge. GraphQL polling is not Core.
            assert_eq!(core.calls.delivery_mutation, 5, "{core:?}");
            assert_eq!(core.refused.delivery_mutation, 0, "{core:?}");
            assert_eq!(core.remaining, Some(RESERVE_AFTER_POLL - 5), "{core:?}");
        },
    );
}

/// The read that confirms an accepted merge spends the reserve too, with or
/// without a wait budget, when the merged view carries no check rollup and the
/// status read must fetch it over REST after GitHub's executor fault. Without
/// a merge request the same read stays under the reserve.
#[test]
fn accepted_merge_is_confirmed_at_the_delivery_reserve_through_the_rest_rollup() {
    isolated(
        "merge_quota::accepted_merge_is_confirmed_at_the_delivery_reserve_through_the_rest_rollup",
        |sandbox| {
            for max_wait_seconds in [0, 30] {
                let (fx, host) = fx_host(sandbox);
                open_for_completion(&fx, &host);
                fx.script_lines("required-checks-outcomes", &["success"]);
                fx.write_forge("merged-omit-rollup", String::new());
                fx.write_forge("rollup-graphql-fault", String::new());
                let now = u64::try_from(Utc::now().timestamp()).unwrap();
                quota_capacity(&fx, now + 300, RESERVE_AFTER_POLL, RESERVE_AFTER_POLL);
                let store = GithubQuotaStore::new(fx.forge.join("quota-confirm"));
                let mut input = fx.complete_input();
                input["max_wait_seconds"] = json!(max_wait_seconds);

                let result = complete_at(&host, &input, now, store.clone())
                    .unwrap_or_else(|error| panic!("wait {max_wait_seconds}s: {error}"));

                assert_eq!(result["merge"]["merged"], true, "{result}");
                assert_eq!(fx.merge_requests(), squash(&fx.candidate), "merged once");
                assert!(
                    fx.forge_calls()
                        .iter()
                        .any(|call| call.contains("/check-runs?")),
                    "the confirmation took the REST rollup fallback"
                );
                assert_eq!(host.status(TASK_ID), TaskStatus::Done);
                let account = github_quota::inherited_account_key(&orbit_common::Env::capture());
                let core = store
                    .status(&GithubQuotaPolicy::default(), &account, now)
                    .resources
                    .into_iter()
                    .find(|resource| resource.resource == github_quota::RESOURCE_CORE)
                    .unwrap();
                assert_eq!(core.refused.delivery_mutation, 0, "{core:?}");
                assert!(core.calls.delivery_mutation >= 2, "{core:?}");
            }
        },
    );
}

/// Calls the `rules/branches` policy read sent to the forge.
fn policy_reads(fx: &Fixture) -> usize {
    fx.forge_calls()
        .iter()
        .filter(|call| call.contains("rules/branches/"))
        .count()
}

fn core_status(store: &GithubQuotaStore, now: u64) -> GithubResourceStatus {
    let account = github_quota::inherited_account_key(&orbit_common::Env::capture());
    store
        .status(&GithubQuotaPolicy::default(), &account, now)
        .resources
        .into_iter()
        .find(|resource| resource.resource == github_quota::RESOURCE_CORE)
        .unwrap()
}

/// Core calls the quota store recorded for the policy read under `class`.
fn policy_consumer_calls(core: &GithubResourceStatus, class: &str) -> u64 {
    core.consumers
        .iter()
        .filter(|entry| {
            entry.consumer.starts_with(&format!("{class} api"))
                && entry.consumer.contains("rules/branches/")
        })
        .map(|entry| entry.calls)
        .sum()
}

fn seed_required_checks_report(host: &DeliveryHost) {
    let report = json!({
        "run_id": "impl-run",
        "criteria": [{
            "criterion": 3,
            "status": "partial",
            "reason": "the PR checks run after handoff",
            "owed_to": "required_checks",
        }]
    });
    locked(&host.history)
        .entry(TASK_ID.to_string())
        .or_default()
        .push(
            TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_REPORTED_EVENT)
                .with_note(Some(report.to_string())),
        );
}

/// Completion's final pass reads the base branch's required-check policy
/// before it requests a merge owed hosted Bubblewrap coverage. That read is a
/// delivery mutation: it may spend the Core delivery reserve, and the merge is
/// still requested once afterwards.
#[test]
fn final_pass_policy_read_spends_the_delivery_reserve() {
    isolated(
        "merge_quota::final_pass_policy_read_spends_the_delivery_reserve",
        |sandbox| {
            let test_id = "orbit-engine example::test";
            let (fx, host) = fx_host(sandbox);
            fx.script_checks(&["success"]);
            open_for_completion(&fx, &host);
            seed_bubblewrap_report(&host, test_id);
            host.script_bubblewrap(vec![Ok(Some(bubblewrap_coverage(
                &fx.candidate,
                &[test_id],
            )))]);
            let now = u64::try_from(Utc::now().timestamp()).unwrap();
            quota_capacity(&fx, now + 300, RESERVE_AFTER_POLL, RESERVE_AFTER_POLL);
            let store = GithubQuotaStore::new(fx.forge.join("quota-final-pass"));
            let reads = policy_reads(&fx);

            let result = complete_at(&host, &fx.complete_input(), now, store.clone()).unwrap();

            assert_eq!(result["merge"]["merged"], true, "{result}");
            assert_eq!(fx.merge_requests(), squash(&fx.candidate), "merged once");
            // Landing's rules read, its reread before the merge, and the
            // owed-evidence rules read. Protection is a Core delivery mutation
            // but not a `rules/branches` read.
            assert_eq!(policy_reads(&fx), reads + 3, "every policy read was sent");
            assert_eq!(
                host.bubblewrap_calls(),
                vec![(42, fx.candidate.clone(), true)],
                "the hosted read followed the policy read as part of the final pass"
            );
            assert_eq!(host.status(TASK_ID), TaskStatus::Done);
            assert_eq!(notes(&host, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT).len(), 1);
            let core = core_status(&store, now);
            assert_eq!(core.refused.delivery_mutation, 0, "{core:?}");
            assert_eq!(core.refused.delivery, 0, "{core:?}");
            // Landing rules and protection, both again before the merge, the
            // owed-evidence rules and protection reads, and the merge. All
            // seven spend Core as delivery mutations.
            assert_eq!(core.calls.delivery_mutation, 7, "{core:?}");
            assert_eq!(
                policy_consumer_calls(&core, "delivery_mutation"),
                3,
                "{core:?}"
            );
            assert_eq!(core.remaining, Some(RESERVE_AFTER_POLL - 7), "{core:?}");
        },
    );
}

/// The same policy read made as an ordinary evidence read stops at the Core
/// delivery reserve: the merge spends the reserve, so the read that follows
/// the merge is refused locally, sends nothing to GitHub and the owed
/// criterion keeps holding. With room above the reserve it is observed.
#[test]
fn ordinary_policy_read_stops_at_the_delivery_reserve() {
    isolated(
        "merge_quota::ordinary_policy_read_stops_at_the_delivery_reserve",
        |sandbox| {
            for (case, capacity, observed) in [
                ("above the reserve", 4000, true),
                ("at the reserve", RESERVE_AFTER_POLL, false),
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = fx_host(row);
                    fx.script_checks(&["success"]);
                    open_for_completion(&fx, &host);
                    seed_required_checks_report(&host);
                    let now = u64::try_from(Utc::now().timestamp()).unwrap();
                    quota_capacity(&fx, now + 300, capacity, capacity);
                    let store = GithubQuotaStore::new(fx.forge.join("quota-ordinary"));

                    let result =
                        complete_at(&host, &fx.complete_input(), now, store.clone()).unwrap();

                    assert_eq!(result["merge"]["merged"], true, "{case}: {result}");
                    assert_eq!(fx.merge_requests(), squash(&fx.candidate), "{case}");
                    let met = notes(&host, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT);
                    let held = notes(&host, UNMET_CRITERIA_HELD_EVENT);
                    let core = core_status(&store, now);
                    if observed {
                        // Landing's rules read, its reread before the merge and
                        // the post-merge ordinary read.
                        assert_eq!(policy_reads(&fx), 3, "{case}");
                        assert_eq!(host.status(TASK_ID), TaskStatus::Done, "{case}");
                        assert_eq!(met.len(), 1, "{case}: {met:?}");
                        assert!(held.is_empty(), "{case}: {held:?}");
                        assert_eq!(core.refused.delivery, 0, "{case}: {core:?}");
                        assert_eq!(policy_consumer_calls(&core, "delivery"), 1, "{case}");
                    } else {
                        // Landing may spend the reserve. The ordinary read after
                        // the merge still sends nothing.
                        assert_eq!(
                            policy_reads(&fx),
                            2,
                            "{case}: only the landing read and its reread were sent"
                        );
                        assert_eq!(host.status(TASK_ID), TaskStatus::Review, "{case}");
                        assert_eq!(result["unmet_criteria_task_ids"], json!([TASK_ID]));
                        assert!(met.is_empty(), "{case}: {met:?}");
                        assert_eq!(held.len(), 1, "{case}: {held:?}");
                        assert!(held[0].contains("criterion 3 partial"), "{case}: {held:?}");
                        assert!(core.refused.delivery >= 1, "{case}: {core:?}");
                        assert_eq!(core.refused.delivery_mutation, 0, "{case}: {core:?}");
                        assert_eq!(
                            core.calls.delivery_mutation, 5,
                            "{case}: landing rules and protection, both again, and the merge"
                        );
                        assert_eq!(policy_consumer_calls(&core, "delivery_mutation"), 2);
                        assert_eq!(policy_consumer_calls(&core, "delivery"), 0);
                    }
                });
            }
        },
    );
}

/// An exhausted Core bucket blocks the final-pass policy read too: nothing
/// is sent, the hosted read never runs, no merge is requested and the
/// criterion is not observed as passed.
#[test]
fn exhausted_core_blocks_the_final_pass_policy_read() {
    isolated(
        "merge_quota::exhausted_core_blocks_the_final_pass_policy_read",
        |sandbox| {
            let test_id = "orbit-engine example::test";
            let (fx, host) = fx_host(sandbox);
            fx.script_checks(&["success"]);
            open_for_completion(&fx, &host);
            seed_bubblewrap_report(&host, test_id);
            host.script_bubblewrap(vec![Ok(Some(bubblewrap_coverage(
                &fx.candidate,
                &[test_id],
            )))]);
            let now = u64::try_from(Utc::now().timestamp()).unwrap();
            quota_capacity(&fx, now + 300, 0, RESERVE_AFTER_POLL);
            let store = GithubQuotaStore::new(fx.forge.join("quota-exhausted"));
            let reads = policy_reads(&fx);

            let error = complete_at(&host, &fx.complete_input(), now, store.clone()).unwrap_err();

            // Exhaustion blocks every class, including the landing policy read,
            // so completion refuses before the hosted Bubblewrap check. The
            // read is not sent.
            let error = error.to_string();
            assert!(
                error.contains("could not be read")
                    && error.contains("refusing to land")
                    && error.contains("refused locally without calling GitHub"),
                "{error}"
            );
            assert_eq!(policy_reads(&fx), reads, "nothing was sent");
            assert!(host.bubblewrap_calls().is_empty(), "no evidence observed");
            assert!(fx.merge_requests().is_empty());
            assert_eq!(host.status(TASK_ID), TaskStatus::Review);
            assert!(notes(&host, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT).is_empty());
            assert!(host.landings().is_empty());
        },
    );
}

#[test]
fn local_quota_refusal_of_unpinned_merge_names_graphql() {
    isolated(
        "merge_quota::local_quota_refusal_of_unpinned_merge_names_graphql",
        |sandbox| {
            let (fx, host) = fx_host(sandbox);
            open_for_completion(&fx, &host);
            // [ORB-39484] An unpinned, ungated run no longer arms auto-merge on
            // a BLOCKED head; once checks pass and it reaches the synchronous
            // `gh pr merge` call, a local quota refusal still names GraphQL.
            fx.script_lines("checks", &["success"]);
            let mut input = fx.complete_ungated_input();
            input.as_object_mut().unwrap().remove("published_head_sha");
            let now = u64::try_from(Utc::now().timestamp()).unwrap();
            let reset = now + 300;
            let store = GithubQuotaStore::new(fx.forge.join("quota-held"));
            quota_capacity(&fx, reset, 4000, 4000);
            refuse_next_merge(
                &host,
                store.clone(),
                github_quota::RESOURCE_GRAPHQL,
                now,
                reset,
            );

            let error = complete_at(&host, &input, now, store).unwrap_err();
            assert_quota_hold(error, github_quota::RESOURCE_GRAPHQL);
            assert_held_candidate(&fx, &host);
            let history = host.history(TASK_ID);
            assert!(!pr_completion_has_mutation_provenance(&history));
            assert_eq!(
                unsent_proof(&history).quota().unwrap().0,
                github_quota::RESOURCE_GRAPHQL
            );
        },
    );
}

fn unsent_proof(history: &[TaskHistoryEntry]) -> PrCompletionMutationUnsent {
    let mut entries = history
        .iter()
        .filter(|entry| entry.event == PR_COMPLETION_MUTATION_UNSENT_EVENT);
    let proof = serde_json::from_str(entries.next().unwrap().note.as_deref().unwrap()).unwrap();
    assert!(entries.next().is_none(), "one unsent proof per attempt");
    proof
}

fn assert_held_candidate(fx: &Fixture, host: &DeliveryHost) {
    assert!(fx.merge_requests().is_empty());
    assert!(
        !fx.forge_calls()
            .iter()
            .any(|call| call == "pr merge" || call == MERGE_CALL)
    );
    assert_eq!(host.status(TASK_ID), TaskStatus::Review);
    assert!(host.landings().is_empty());
    assert_eq!(fx.remote_tip(BRANCH), fx.candidate);
    assert_eq!(fx.remote_tip(BASE), fx.base_sha);
}

fn assert_quota_hold(error: OrbitError, resource: &str) {
    assert!(
        matches!(
            error,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::MergeQuotaUnsent,
                ..
            }
        ),
        "{error}"
    );
    assert!(error.to_string().contains(resource), "{error}");
}

fn quota_capacity(fx: &Fixture, reset: u64, core: u64, graphql: u64) {
    fx.write_forge(
        "merge-quota-limit",
        json!({"resources": {
            "core": {"limit": 5000, "remaining": core, "reset": reset},
            "graphql": {"limit": 5000, "remaining": graphql, "reset": reset},
        }})
        .to_string(),
    );
}

fn refuse_next_merge(
    host: &DeliveryHost,
    store: GithubQuotaStore,
    resource: &'static str,
    now: u64,
    reset: u64,
) {
    // An independent request exhausts the same credential's quota after the
    // status/check/capability reads. Only then can the guard refuse this call.
    *locked(&host.before_merge) = Some(Box::new(move || {
        let account = github_quota::inherited_account_key(&orbit_common::Env::capture());
        store.record_throttle(
            &GithubQuotaPolicy::default(),
            &account,
            resource,
            &orbit_common::ProviderReadThrottle {
                reset_epoch_seconds: Some(reset),
                ..Default::default()
            },
            now,
        );
    }));
}

fn complete_at(
    host: &DeliveryHost,
    input: &Value,
    now: u64,
    store: GithubQuotaStore,
) -> Res<Value> {
    orbit_engine::test_support::with_prerequisite_clock(
        move || now * 1000,
        |_, _| {},
        || {
            github_quota::with_scoped_guard(store, GithubQuotaPolicy::default(), || {
                action(host, "pr_complete", input)
            })
        },
    )
}

#[test]
fn local_graphql_pr_view_refusal_holds_pr_complete_only_before_mutation() {
    isolated(
        "merge_quota::local_graphql_pr_view_refusal_holds_pr_complete_only_before_mutation",
        |sandbox| {
            // No merge/auto-merge request: `pr_complete` ends held as
            // `delivery_forge_observation_unavailable` naming the reset time,
            // without running final recovery or calling `gh pr view`.
            let (fx, host) = fx_host(sandbox);
            open_for_completion(&fx, &host);
            let calls_before = fx.forge_calls().len();
            let now = u64::try_from(Utc::now().timestamp()).unwrap();
            let reset = now + 300;
            let reset_rfc3339 = chrono::DateTime::from_timestamp(i64::try_from(reset).unwrap(), 0)
                .unwrap()
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let store = GithubQuotaStore::new(fx.forge.join("graphql-pr-view-quota"));
            let account = github_quota::inherited_account_key(&orbit_common::Env::capture());
            store.record_throttle(
                &GithubQuotaPolicy::default(),
                &account,
                github_quota::RESOURCE_GRAPHQL,
                &orbit_common::ProviderReadThrottle {
                    reset_epoch_seconds: Some(reset),
                    ..Default::default()
                },
                now,
            );
            host.script("setup", json!({"workspace_path": fx.repo}));
            host.script(
                "test_final_decision",
                json!({
                    "decision": "escalate", "fault": "implementer", "fault_evidence": "fixture",
                    "diagnosis": "agent was called", "human_action": "inspect"
                }),
            );
            let input = fx.complete_input();
            let asset = json!({
            "schemaVersion":2,"kind":"Job","metadata":{"name":"pr_view_quota_fixture"},
            "spec":{"state":"enabled","kind":"workflow","steps":[
                {"id":"setup","spec":{"type":"deterministic","action":"setup","config":{}}},
                {"id":"pr_complete", "default_input":input,
                 "spec":{"type":"deterministic","action":"pr_complete","config":{}}}
            ]}});
            let mut job = load_job_asset(&asset.to_string()).unwrap().spec;
            job.final_recovery_activity = Some("test_final_decision".into());
            job.resolved_final_recovery_activity = Some(load_activity_asset(&json!({
                "schemaVersion":2,"kind":"Activity","metadata":{"name":"test_final_decision"},
                "spec":{"type":"deterministic","description":"fixture",
                    "action":"test_final_decision","config":{}}
            }).to_string()).unwrap().spec);
            let audit = tempfile::tempdir().unwrap();
            let (writer, _, _) = build_writer_and_sinks(audit.path(), RUN_ID);
            let result = github_quota::with_scoped_guard(
                store.clone(),
                GithubQuotaPolicy::default(),
                || {
                    execute_job_with_resume(
                        &job,
                        json!({"task_ids":[TASK_ID]}),
                        RUN_ID,
                        writer,
                        &host,
                        None,
                    )
                },
            );
            let Err(DispatchError::DeliveryRefused {
                action: held_action,
                refusal: DeliveryRefusal::ForgeObservationUnavailable,
                message,
                ..
            }) = &result
            else {
                panic!("expected ForgeObservationUnavailable hold, got {result:?}");
            };
            assert_eq!(held_action, "pr_complete");
            assert!(message.contains(&reset_rfc3339), "{message}");
            assert!(message.contains("`graphql`"), "{message}");
            assert!(!locked(&host.scripted_inputs).contains_key("test_final_decision"));
            assert!(
                !fx.forge_calls()[calls_before..]
                    .iter()
                    .any(|call| call == "pr view" || call == "pr merge" || call == MERGE_CALL),
                "{:?}",
                &fx.forge_calls()[calls_before..]
            );
            assert_held_candidate(&fx, &host);

            // With merge/auto-merge provenance in task history, keep the raw
            // typed refusal instead of claiming no merge request was sent.
            for operation in ["merge", "auto_merge"] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = fx_host(row);
                    open_for_completion(&fx, &host);
                    let account =
                        github_quota::inherited_account_key(&orbit_common::Env::capture());
                    let store = GithubQuotaStore::new(fx.forge.join("graphql-mutated"));
                    store.record_throttle(
                        &GithubQuotaPolicy::default(),
                        &account,
                        github_quota::RESOURCE_GRAPHQL,
                        &orbit_common::ProviderReadThrottle {
                            reset_epoch_seconds: Some(reset),
                            ..Default::default()
                        },
                        now,
                    );
                    host.apply_task_automation_update(
                        TASK_ID,
                        TaskAutomationUpdate {
                            append_history: vec![
                                TaskHistoryEntry::new(
                                    Utc::now(),
                                    "system",
                                    PR_COMPLETION_MUTATION_STARTED_EVENT,
                                )
                                .with_note(Some(
                                    json!({
                                        "run_id": RUN_ID,
                                        "operation": operation,
                                        "pr_number": PR_NUMBER,
                                        "head_sha": fx.candidate,
                                    })
                                    .to_string(),
                                )),
                            ],
                            ..Default::default()
                        },
                    )
                    .unwrap();
                    let error = complete_at(&host, &fx.complete_input(), now, store).unwrap_err();
                    let failure = error
                        .private_vcs_failure()
                        .unwrap_or_else(|| panic!("{operation}: expected PrivateVcs, got {error}"));
                    assert_eq!(
                        failure.class,
                        PrivateVcsFailureClass::LocalGraphqlPrViewQuotaRefused,
                        "{operation}"
                    );
                    let throttle = failure
                        .read_throttle
                        .as_ref()
                        .expect("refusal carries throttle");
                    assert_eq!(throttle.reset_epoch_seconds, Some(reset), "{operation}");
                    assert!(throttle.local_core_hold.is_none(), "{operation}");
                    assert_held_candidate(&fx, &host);
                });
            }

            // A non-quota `gh pr view` error keeps its existing failure behavior.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = fx_host(row);
                open_for_completion(&fx, &host);
                quota_capacity(&fx, reset, 4000, 4000);
                fx.script_pr_views(&["HTTP 404: pull request not found"]);
                let store = GithubQuotaStore::new(fx.forge.join("non-quota-view"));
                let error = complete_at(&host, &fx.complete_input(), now, store).unwrap_err();
                let failure = error
                    .private_vcs_failure()
                    .unwrap_or_else(|| panic!("expected PrivateVcs, got {error}"));
                assert_eq!(failure.class, PrivateVcsFailureClass::Other);
                assert!(failure.read_throttle.is_none());
                assert!(error.to_string().contains("404"), "{error}");
                assert_eq!(host.status(TASK_ID), TaskStatus::Review);
            });
        },
    );
}

/// Regression test for `pr_open` quota holds beyond `gh pr list` (local
/// `gh repo view` refusal during screenshot publication and GitHub quota
/// refusals of `gh pr create`), resume reuse/creation without a second push,
/// and the neighbouring refusals that must keep failing.
#[test]
fn pr_open_quota_refusal_holds_repo_view_and_pr_create_and_resumes_cleanly() {
    isolated(
        "merge_quota::pr_open_quota_refusal_holds_repo_view_and_pr_create_and_resumes_cleanly",
        |sandbox| {
            let now = u64::try_from(Utc::now().timestamp()).unwrap();
            let reset = now + 300;
            let reset_text = chrono::DateTime::from_timestamp(i64::try_from(reset).unwrap(), 0)
                .unwrap()
                .to_rfc3339();
            let png_bytes = b"\x89PNG\r\n\x1a\nfake-shot";

            let build_job = |open_input: Value| {
                let asset = json!({
                    "schemaVersion": 2,
                    "kind": "Job",
                    "metadata": {"name": "pr_open_quota_widening"},
                    "spec": {
                        "state": "enabled",
                        "kind": "workflow",
                        "steps": [
                            {
                                "id": "git_push",
                                "spec": {
                                    "type": "deterministic",
                                    "action": "push_step",
                                    "config": {}
                                }
                            },
                            {"id": "pr_open", "default_input": open_input,
                             "spec": {"type": "deterministic", "action": "pr_open", "config": {}}}
                        ]
                    }
                });
                let mut job = load_job_asset(&asset.to_string()).unwrap().spec;
                let activity = |action: &str| {
                    load_activity_asset(
                        &json!({
                            "schemaVersion": 2,
                            "kind": "Activity",
                            "metadata": {"name": action},
                            "spec": {"type": "deterministic", "description": "fixture",
                                     "action": action, "config": {}}
                        })
                        .to_string(),
                    )
                    .unwrap()
                    .spec
                };
                job.steps[1].recovery_activity = Some("test_recovery".into());
                job.steps[1].resolved_recovery_activity = Some(activity("test_recovery"));
                job.final_recovery_activity = Some("test_final_decision".into());
                job.resolved_final_recovery_activity = Some(activity("test_final_decision"));
                job.failure_activity = Some("test_failure".into());
                job.resolved_failure_activity = Some(activity("test_failure"));
                job
            };

            let seed_recovery = |host: &DeliveryHost, fx: &Fixture| {
                host.script(
                    "push_step",
                    json!({"pushed": true, "workspace_path": fx.repo}),
                );
                host.script("test_recovery", json!({"recovered": true}));
                host.script("test_failure", json!({}));
                host.script(
                    "test_final_decision",
                    json!({
                        "decision": "escalate",
                        "fault": "implementer",
                        "fault_evidence": "fixture",
                        "diagnosis": "agent was called",
                        "human_action": "inspect"
                    }),
                );
            };

            let configure_screenshots = |host: &DeliveryHost| {
                locked(&host.tasks)
                    .get_mut(TASK_ID)
                    .expect("seeded task")
                    .tags
                    .push("ui".to_string());
                locked(&host.pr_config).conventions.screenshot_section =
                    orbit_types::workflow::ScreenshotSection::Auto;
                host.put_artifact_bytes(TASK_ID, "screenshots/view-dark-1440.png", png_bytes);
            };

            let exhaust_graphql = |store: &GithubQuotaStore| {
                store.record_throttle(
                    &GithubQuotaPolicy::default(),
                    &github_quota::inherited_account_key(&orbit_common::Env::capture()),
                    github_quota::RESOURCE_GRAPHQL,
                    &orbit_common::ProviderReadThrottle {
                        reset_epoch_seconds: Some(reset),
                        ..Default::default()
                    },
                    now,
                );
            };

            let assert_held_without_recovery =
                |result: &Result<orbit_engine::JobOutcome, DispatchError>,
                 host: &DeliveryHost,
                 writer: &std::sync::Arc<orbit_engine::V2AuditWriter>,
                 label: &str| {
                    let Err(
                        error @ DispatchError::DeliveryRefused {
                            action,
                            refusal,
                            cause,
                            ..
                        },
                    ) = result
                    else {
                        panic!("{label}: expected held run, got {result:?}");
                    };
                    assert_eq!(action, "pr_open", "{label}");
                    assert_eq!(
                        *refusal,
                        DeliveryRefusal::ForgeObservationUnavailable,
                        "{label}"
                    );
                    assert_eq!(
                        *cause,
                        Some(HeldStepCause::PrOpenGraphqlQuota {
                            reset_epoch_seconds: reset,
                            delivery_task_ids: vec![TASK_ID.to_string()],
                        }),
                        "{label}"
                    );
                    let message = error.to_string();
                    assert!(message.contains(&reset_text), "{label}: {message}");
                    assert!(
                        message.contains(&format!("orbit job resume {RUN_ID}")),
                        "{label}: {message}"
                    );
                    let events = writer.events_snapshot().expect("audit events");
                    let finished: Vec<_> = events
                        .iter()
                        .filter_map(|event| match &event.kind {
                            V2AuditEventKind::StepFinished {
                                step_id,
                                outcome,
                                error_code,
                                ..
                            } if step_id == "pr_open" => {
                                Some((outcome.as_str(), error_code.as_deref()))
                            }
                            _ => None,
                        })
                        .collect();
                    assert_eq!(
                        finished,
                        vec![(
                            "held",
                            Some(DeliveryRefusal::ForgeObservationUnavailable.error_code())
                        )],
                        "{label}: {finished:?}"
                    );
                    assert_eq!(host.status(TASK_ID), TaskStatus::InProgress, "{label}");
                    let ran = |action: &str| locked(&host.scripted_inputs).contains_key(action);
                    assert!(!ran("test_recovery"), "{label}: step recovery must not run");
                    assert!(
                        !ran("test_final_decision"),
                        "{label}: final recovery must not run"
                    );
                    assert!(
                        !ran("applied_final_recovery"),
                        "{label}: final recovery must not apply"
                    );
                    assert!(
                        !ran("test_failure"),
                        "{label}: failure handoff must not run"
                    );
                };

            let resume_from_push_checkpoint =
                |job: &orbit_types::workflow::activity_job::JobV2,
                 host: &DeliveryHost,
                 fx: &Fixture| {
                    // Record that step 0 (`git_push`) already succeeded so the
                    // resumed run skips it and never pushes a second candidate.
                    locked(&host.scripted_inputs).remove("push_step");
                    let mut state = orbit_types::workflow::PipelineState::new(
                        RUN_ID.into(),
                        "pr_open_quota_widening".into(),
                        json!({"task_ids": [TASK_ID]}),
                    );
                    state.record_step(
                        0,
                        orbit_types::workflow::JobRunState::Success,
                        Some(json!({"pushed": true})),
                        None,
                    );
                    let audit = tempfile::tempdir().unwrap();
                    let (writer, _, _) = build_writer_and_sinks(audit.path(), "jrun-resumed");
                    let outcome = execute_job_with_resume(
                        job,
                        json!({"task_ids": [TASK_ID]}),
                        "jrun-resumed",
                        writer,
                        host,
                        Some(&state),
                    )
                    .expect("resumed run succeeds");
                    assert!(outcome.success, "{outcome:?}");
                    assert!(
                        !locked(&host.scripted_inputs).contains_key("push_step"),
                        "resumed run must not push a second candidate"
                    );
                    let _ = fx;
                    outcome.pipeline["pr_open"].clone()
                };

            // 1. Local quota refusal of `gh repo view` (screenshot evidence URL)
            //    holds the owner run until reset, then resumes without pushing
            //    a second candidate (both creating one PR and reusing an open PR).
            for pr_already_open in [false, true] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = fx_host(row);
                    seed_recovery(&host, &fx);
                    configure_screenshots(&host);
                    let store = GithubQuotaStore::new(fx.forge.join("repo-view-quota"));
                    exhaust_graphql(&store);
                    let job = build_job(fx.open_input(&fx.candidate, &fx.base_sha));
                    let audit = tempfile::tempdir().unwrap();
                    let (writer, _, _) = build_writer_and_sinks(audit.path(), RUN_ID);
                    let result = github_quota::with_scoped_guard(
                        store,
                        GithubQuotaPolicy::default(),
                        || {
                            execute_job_with_resume(
                                &job,
                                json!({"task_ids": [TASK_ID]}),
                                RUN_ID,
                                writer.clone(),
                                &host,
                                None,
                            )
                        },
                    );
                    assert_held_without_recovery(&result, &host, &writer, "local repo view");
                    assert!(
                        !fx.forge_calls().iter().any(|call| call == "repo view"),
                        "local refusal must not invoke gh repo view: {:?}",
                        fx.forge_calls()
                    );
                    assert!(
                        !fx.forge_calls().iter().any(|call| call == "pr create"),
                        "{:?}",
                        fx.forge_calls()
                    );
                    let evidence_commit = fx.remote_parse("refs/orbit/evidence/T-LANDING");

                    if pr_already_open {
                        fx.write_forge("pr-head", format!("{BRANCH}\n"));
                        fx.write_forge("pr-base", "agent-main\n");
                    }
                    let pr_open = resume_from_push_checkpoint(&job, &host, &fx);
                    assert_eq!(
                        fx.remote_parse("refs/orbit/evidence/T-LANDING"),
                        evidence_commit,
                        "resumed screenshot step reuses the evidence commit"
                    );
                    let creates = fx
                        .forge_calls()
                        .into_iter()
                        .filter(|call| call == "pr create")
                        .count();
                    if pr_already_open {
                        assert_eq!(pr_open["pr_reused"], true, "{pr_open}");
                        assert_eq!(pr_open["pr_created"], false, "{pr_open}");
                        assert_eq!(creates, 0, "reused open PR must not create another");
                    } else {
                        assert_eq!(pr_open["pr_created"], true, "{pr_open}");
                        assert_eq!(pr_open["pr_reused"], false, "{pr_open}");
                        assert_eq!(creates, 1, "resumed run creates exactly one PR");
                    }
                });
            }

            // 2. GitHub quota refusal of `gh pr create` with a known reset
            //    (via `X-RateLimit-Reset` header, and via `gh api rate_limit`
            //    when `gh` omits response headers) holds until reset, and
            //    resumes cleanly for both reuse and single-create cases.
            for (label, with_header, pr_already_open) in [
                ("remote pr create header", true, false),
                ("remote pr create rate_limit create", false, false),
                ("remote pr create rate_limit reuse", false, true),
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = fx_host(row);
                    seed_recovery(&host, &fx);
                    if with_header {
                        fx.write_forge(
                            "pr-create-failure",
                            format!(
                                "GraphQL: API rate limit already exceeded for user ID 270255973.\n\
                                 X-RateLimit-Reset: {reset}\n"
                            ),
                        );
                    } else {
                        fx.write_forge(
                            "pr-create-failure",
                            "GraphQL: API rate limit already exceeded for user ID 270255973.\n",
                        );
                        quota_capacity(&fx, reset, 4000, 0);
                    }
                    let job = build_job(fx.open_input(&fx.candidate, &fx.base_sha));
                    let audit = tempfile::tempdir().unwrap();
                    let (writer, _, _) = build_writer_and_sinks(audit.path(), RUN_ID);
                    let result = execute_job_with_resume(
                        &job,
                        json!({"task_ids": [TASK_ID]}),
                        RUN_ID,
                        writer.clone(),
                        &host,
                        None,
                    );
                    assert_held_without_recovery(&result, &host, &writer, label);

                    std::fs::remove_file(fx.forge.join("pr-create-failure")).unwrap();
                    if pr_already_open {
                        fx.write_forge("pr-head", format!("{BRANCH}\n"));
                        fx.write_forge("pr-base", "agent-main\n");
                    }
                    let creates_before_resume = fx
                        .forge_calls()
                        .into_iter()
                        .filter(|call| call == "pr create")
                        .count();
                    assert_eq!(creates_before_resume, 1, "{label}");
                    let pr_open = resume_from_push_checkpoint(&job, &host, &fx);
                    let creates_after_resume = fx
                        .forge_calls()
                        .into_iter()
                        .filter(|call| call == "pr create")
                        .count();
                    if pr_already_open {
                        assert_eq!(pr_open["pr_reused"], true, "{label}: {pr_open}");
                        assert_eq!(pr_open["pr_created"], false, "{label}: {pr_open}");
                        assert_eq!(
                            creates_after_resume, creates_before_resume,
                            "{label}: resumed reuse must not call pr create"
                        );
                    } else {
                        assert_eq!(pr_open["pr_created"], true, "{label}: {pr_open}");
                        assert_eq!(pr_open["pr_reused"], false, "{label}: {pr_open}");
                        assert_eq!(
                            creates_after_resume,
                            creates_before_resume + 1,
                            "{label}: resumed run creates exactly one PR"
                        );
                    }
                });
            }

            // 3. Neighbouring outcomes that must stay failures:
            //    a) non-quota refusal fails the step;
            //    b) claimed leaf keeps its failure for its owner to settle;
            //    c) quota refusal with no known reset is not held with an
            //       invented time (including with the host guard on, where
            //       `record_throttle` writes a fallback refresh hold).
            in_fresh_row(sandbox, |row| {
                let (fx, host) = fx_host(row);
                seed_recovery(&host, &fx);
                fx.write_forge("pr-create-failure", "HTTP 403: forbidden\n");
                let job = build_job(fx.open_input(&fx.candidate, &fx.base_sha));
                let audit = tempfile::tempdir().unwrap();
                let (writer, _, _) = build_writer_and_sinks(audit.path(), RUN_ID);
                let result = execute_job_with_resume(
                    &job,
                    json!({"task_ids": [TASK_ID], "workspace_path": fx.repo}),
                    RUN_ID,
                    writer.clone(),
                    &host,
                    None,
                );
                assert!(
                    matches!(
                        &result,
                        Err(DispatchError::JobExecution(_))
                            | Err(DispatchError::DeterministicActionFailed { .. })
                    ),
                    "non-quota failure must fail the step: {result:?}"
                );
                let events = writer.events_snapshot().expect("audit events");
                assert!(events.iter().any(|event| matches!(
                    &event.kind,
                    V2AuditEventKind::StepFinished { step_id, outcome, .. }
                        if step_id == "pr_open" && outcome == "error"
                )));
                assert!(locked(&host.scripted_inputs).contains_key("test_final_decision"));
                assert!(locked(&host.scripted_inputs).contains_key("test_failure"));
            });

            for claimed_case in ["local_repo_view", "remote_pr_create"] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = fx_host(row);
                    seed_recovery(&host, &fx);
                    let job = build_job(fx.open_input(&fx.candidate, &fx.base_sha));
                    let audit = tempfile::tempdir().unwrap();
                    let (writer, _, _) = build_writer_and_sinks(audit.path(), RUN_ID);
                    let claimed_input = json!({
                        "task_ids": [TASK_ID],
                        "workspace_path": fx.repo,
                        "claimed": true,
                    });
                    let result = if claimed_case == "local_repo_view" {
                        configure_screenshots(&host);
                        let store = GithubQuotaStore::new(fx.forge.join("claimed-repo-view"));
                        exhaust_graphql(&store);
                        github_quota::with_scoped_guard(store, GithubQuotaPolicy::default(), || {
                            execute_job_with_resume(
                                &job,
                                claimed_input.clone(),
                                RUN_ID,
                                writer.clone(),
                                &host,
                                None,
                            )
                        })
                    } else {
                        fx.write_forge(
                            "pr-create-failure",
                            format!(
                                "GraphQL: API rate limit already exceeded for user ID 270255973.\n\
                                 X-RateLimit-Reset: {reset}\n"
                            ),
                        );
                        execute_job_with_resume(
                            &job,
                            claimed_input,
                            RUN_ID,
                            writer.clone(),
                            &host,
                            None,
                        )
                    };
                    assert!(
                        matches!(
                            &result,
                            Err(DispatchError::PrOpenGraphqlQuota {
                                reset_epoch_seconds,
                                ..
                            }) if *reset_epoch_seconds == reset
                        ),
                        "{claimed_case}: claimed leaf must keep typed failure for owner: {result:?}"
                    );
                    let events = writer.events_snapshot().expect("audit events");
                    assert!(events.iter().any(|event| matches!(
                        &event.kind,
                        V2AuditEventKind::StepFinished { step_id, outcome, .. }
                            if step_id == "pr_open" && outcome == "error"
                    )));
                    assert!(
                        locked(&host.scripted_inputs).contains_key("test_final_decision"),
                        "{claimed_case}"
                    );
                    assert!(
                        locked(&host.scripted_inputs).contains_key("test_failure"),
                        "{claimed_case}"
                    );
                });
            }

            // Each refusal runs with step recovery on. Under the guard, the retry
            // is a second call that this host's own cooldown refuses locally.
            let primary = "GraphQL: API rate limit already exceeded for user ID 270255973.\n";
            let out_of_range = format!("{primary}X-RateLimit-Reset: {}\n", u64::MAX / 2);
            let past = format!("{primary}X-RateLimit-Reset: {}\n", now - 60);
            for (label, stderr, with_guard, graphql_left) in [
                (
                    "primary without rate_limit (unguarded)",
                    primary,
                    false,
                    None,
                ),
                (
                    "primary, then the local cooldown (guarded)",
                    primary,
                    true,
                    None,
                ),
                (
                    "primary while GitHub reports calls left",
                    primary,
                    false,
                    Some(5),
                ),
                ("reset out of range", out_of_range.as_str(), true, None),
                ("reset already past", past.as_str(), false, None),
                (
                    "primary that names no bucket",
                    "gh: API rate limit exceeded for user ID 270255973. (HTTP 403)\n",
                    false,
                    Some(0),
                ),
                (
                    "secondary without reset or retry-after",
                    "gh: You have exceeded a secondary rate limit (HTTP 403)\n",
                    false,
                    None,
                ),
            ] {
                in_fresh_row(sandbox, |row| {
                    let (fx, host) = fx_host(row);
                    seed_recovery(&host, &fx);
                    fx.write_forge("pr-create-failure", stderr);
                    if let Some(left) = graphql_left {
                        quota_capacity(&fx, reset, 4000, left);
                    }
                    let job = build_job(fx.open_input(&fx.candidate, &fx.base_sha));
                    let audit = tempfile::tempdir().unwrap();
                    let (writer, _, _) = build_writer_and_sinks(audit.path(), RUN_ID);
                    let run = || {
                        execute_job_with_resume(
                            &job,
                            json!({"task_ids": [TASK_ID], "workspace_path": fx.repo}),
                            RUN_ID,
                            writer.clone(),
                            &host,
                            None,
                        )
                    };
                    let result = if with_guard {
                        let store = GithubQuotaStore::new(fx.forge.join("unknown-reset-guard"));
                        github_quota::with_scoped_guard(store, GithubQuotaPolicy::default(), run)
                    } else {
                        run()
                    };
                    assert!(
                        !matches!(
                            &result,
                            Err(DispatchError::DeliveryRefused { .. })
                                | Err(DispatchError::PrOpenGraphqlQuota { .. })
                        ),
                        "{label}: quota refusal without known reset must not hold with an invented time: {result:?}"
                    );
                    assert!(
                        result.is_err(),
                        "{label}: unknown-reset refusal must fail: {result:?}"
                    );
                    assert!(
                        locked(&host.scripted_inputs).contains_key("test_recovery"),
                        "{label}: step recovery must have run"
                    );
                    if with_guard {
                        let creates = fx
                            .forge_calls()
                            .into_iter()
                            .filter(|call| call == "pr create");
                        assert_eq!(creates.count(), 1, "{label}: the retry is refused locally");
                        let error = result.unwrap_err().to_string();
                        assert!(error.contains("refused locally"), "{label}: {error}");
                        assert!(
                            !error.contains(&format!("may resume at {}", u64::MAX / 2)),
                            "{label}: an unusable time is not recorded: {error}"
                        );
                    }
                    let events = writer.events_snapshot().expect("audit events");
                    assert!(events.iter().any(|event| matches!(
                        &event.kind,
                        V2AuditEventKind::StepFinished { step_id, outcome, .. }
                            if step_id == "pr_open" && outcome == "error"
                    )));
                });
            }

            // A later `Retry-After` outlasts the reset GitHub named with it, for the
            // refused job and for the next one the shared record refuses locally.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = fx_host(row);
                fx.write_forge(
                    "pr-create-failure",
                    format!("{primary}X-RateLimit-Reset: {reset}\nRetry-After: 1800\n"),
                );
                let store = GithubQuotaStore::new(fx.forge.join("later-retry-after"));
                let open = || {
                    action_err(
                        &host,
                        "pr_open",
                        &fx.open_input(&fx.candidate, &fx.base_sha),
                    )
                };
                let errors =
                    github_quota::with_scoped_guard(store, GithubQuotaPolicy::default(), || {
                        [open(), open()]
                    });
                assert!(!errors[0].to_string().contains("refused locally"));
                assert!(errors[1].to_string().contains("refused locally"));
                for error in errors {
                    let settled = error
                        .private_vcs_failure()
                        .and_then(|failure| failure.read_throttle.as_ref()?.reset_epoch_seconds);
                    assert!(settled >= Some(now + 1_800), "{settled:?}: {error}");
                }
            });

            // A source repair refused after its pull request was read, at the
            // ready mutation: nothing resumes it, so it must not promise that.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = fx_host(row);
                host.set_conventions(orbit_types::workflow::DeliveryConventions {
                    agent_sections: vec!["Rollback".into()],
                    required_sections: vec!["Rollback".into()],
                    ..Default::default()
                });
                let input = fx.open_input(&fx.candidate, &fx.base_sha);
                assert_eq!(action_ok(&host, "pr_open", &input)["draft"], true);
                seed_recovery(&host, &fx);
                host.put_artifact(
                    TASK_ID,
                    orbit_types::workflow::PR_SECTIONS_ARTIFACT,
                    r#"{"sections":{"Rollback":"The change can be reverted."}}"#,
                );
                fx.write_forge(
                    "ready-failure",
                    format!("{primary}X-RateLimit-Reset: {reset}\n"),
                );
                let audit = tempfile::tempdir().unwrap();
                let (writer, _, _) = build_writer_and_sinks(audit.path(), RUN_ID);
                let result = execute_job_with_resume(
                    &build_job(input),
                    json!({"task_ids": [TASK_ID], orbit_types::workflow::SOURCE_REPAIR_KEY: {}}),
                    RUN_ID,
                    writer,
                    &host,
                    None,
                );
                let Err(DispatchError::DeliveryRefused { message, .. }) = &result else {
                    panic!("expected held source repair, got {result:?}");
                };
                assert!(fx.forge_calls().iter().any(|call| call == "pr ready"));
                assert!(message.contains(&reset_text), "{message}");
                assert!(message.contains("covers one attempt only"), "{message}");
                assert!(message.contains("orbit task settle-merged"), "{message}");
                assert!(
                    !message.contains("looks for an open pull request"),
                    "{message}"
                );
            });

            // A pre-upgrade quota record on disk (active `held_until` without
            // `held_by_cooldown`) still throttles `gh repo view` locally, but
            // must not surface as a confirmed `pr_open` quota hold.
            in_fresh_row(sandbox, |row| {
                let (fx, host) = fx_host(row);
                seed_recovery(&host, &fx);
                configure_screenshots(&host);
                let store = GithubQuotaStore::new(fx.forge.join("legacy-unknown-provenance"));
                let account = github_quota::inherited_account_key(&orbit_common::Env::capture());
                std::fs::create_dir_all(store.directory()).unwrap();
                std::fs::write(
                    store.directory().join(format!("{account}.json")),
                    json!({
                        "refresh_claimed_at": now,
                        "refreshed_at": now,
                        "resources": {
                            "graphql": {
                                "held_until": reset,
                                "window_ends_at": reset,
                                "window_exhausted": true
                            }
                        }
                    })
                    .to_string(),
                )
                .unwrap();
                let job = build_job(fx.open_input(&fx.candidate, &fx.base_sha));
                let audit = tempfile::tempdir().unwrap();
                let (writer, _, _) = build_writer_and_sinks(audit.path(), RUN_ID);
                let result =
                    github_quota::with_scoped_guard(store, GithubQuotaPolicy::default(), || {
                        execute_job_with_resume(
                            &job,
                            json!({"task_ids": [TASK_ID], "workspace_path": fx.repo}),
                            RUN_ID,
                            writer.clone(),
                            &host,
                            None,
                        )
                    });
                assert!(
                    !matches!(
                        &result,
                        Err(DispatchError::DeliveryRefused { .. })
                            | Err(DispatchError::PrOpenGraphqlQuota { .. })
                    ),
                    "legacy hold without provenance must not admit a timed pr_open hold: {result:?}"
                );
                let error = result
                    .expect_err("legacy hold must still refuse pr_open")
                    .to_string();
                assert!(error.contains("refused locally"), "{error}");
                assert!(
                    !fx.forge_calls().iter().any(|call| call == "repo view"),
                    "legacy hold must still throttle locally without calling gh repo view: {:?}",
                    fx.forge_calls()
                );
                let events = writer.events_snapshot().expect("audit events");
                assert!(events.iter().any(|event| matches!(
                    &event.kind,
                    V2AuditEventKind::StepFinished { step_id, outcome, .. }
                        if step_id == "pr_open" && outcome == "error"
                )));
            });
        },
    );
}

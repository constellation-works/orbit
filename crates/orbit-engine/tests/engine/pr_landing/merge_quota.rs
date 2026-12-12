//! A local quota refusal discharges only the mutation the guard stopped.

use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore};
use orbit_types::workflow::{
    DeliveryRefusal, PR_COMPLETION_MUTATION_UNSENT_EVENT, PrCompletionMutationUnsent,
    pr_completion_has_mutation_provenance,
};

use super::*;

/// Core calls left when the merge is requested: exactly the delivery reserve.
const RESERVE_AFTER_POLL: u64 = 100;

#[test]
fn local_graphql_pr_list_refusal_reaches_owner_recovery() {
    isolated(
        "merge_quota::local_graphql_pr_list_refusal_reaches_owner_recovery",
        |sandbox| {
            for claimed in [false, true] {
                let (fx, host) = fx_host(sandbox);
                let now = u64::try_from(Utc::now().timestamp()).unwrap();
                let reset = now + 300;
                let store = GithubQuotaStore::new(fx.forge.join("graphql-quota"));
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
                let input = fx.open_input(&fx.candidate, &fx.base_sha);
                let asset = json!({
                "schemaVersion":2,"kind":"Job","metadata":{"name":"quota_fixture"},
                "spec":{"state":"enabled","kind":"workflow","steps":[
                    {"id":"setup","spec":{"type":"deterministic","action":"setup","config":{}}},
                    {"id":"pr_open", "default_input":input,
                     "spec":{"type":"deterministic","action":"pr_open","config":{}}}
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
                let result =
                    github_quota::with_scoped_guard(store, GithubQuotaPolicy::default(), || {
                        execute_job_with_resume(
                            &job,
                            json!({"task_ids":[TASK_ID],"claimed":claimed}),
                            RUN_ID,
                            writer,
                            &host,
                            None,
                        )
                    });
                assert!(result.is_err() || result.as_ref().is_ok_and(|outcome| !outcome.success));
                let Err(DispatchError::PrOpenGraphqlQuota {
                    reset_epoch_seconds,
                    ..
                }) = &result
                else {
                    panic!("expected typed quota refusal: {result:?}");
                };
                assert_eq!(*reset_epoch_seconds, reset);
                assert!(
                    !fx.forge_calls()
                        .iter()
                        .any(|call| call == "pr list" || call == "pr create")
                );
                let applied = host.scripted_input("applied_final_recovery");
                if claimed {
                    assert_eq!(
                        applied["decision"], "escalate",
                        "claimed leaf is judged by its owner"
                    );
                    assert!(host.scripted_input("test_final_decision").is_object());
                } else {
                    assert_eq!(applied["decision"], "requeue", "{applied}");
                    assert!(!locked(&host.scripted_inputs).contains_key("test_final_decision"));
                }
            }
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
                assert_eq!(proof.resource, github_quota::RESOURCE_CORE);
                assert_eq!(proof.reset_epoch_seconds, reset);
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

/// The merge request spends the delivery reserve that completion's polling
/// reads may not: with the bucket at the reserve, the merge still goes out.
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
            assert_eq!(core.calls.delivery_mutation, 1, "{core:?}");
            assert_eq!(core.refused.delivery_mutation, 0, "{core:?}");
            assert_eq!(core.remaining, Some(RESERVE_AFTER_POLL - 1), "{core:?}");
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

#[test]
fn local_quota_refusal_of_auto_merge_names_graphql() {
    isolated(
        "merge_quota::local_quota_refusal_of_auto_merge_names_graphql",
        |sandbox| {
            let (fx, host) = fx_host(sandbox);
            open_for_completion(&fx, &host);
            fx.script_lines("checks", &["merge_pending"]);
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
                unsent_proof(&history).resource,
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

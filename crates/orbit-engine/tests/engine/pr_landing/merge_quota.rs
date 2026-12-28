//! A local quota refusal discharges only the mutation the guard stopped.

use orbit_common::PrivateVcsFailureClass;
use orbit_tools::github_quota::{self, GithubQuotaPolicy, GithubQuotaStore, GithubResourceStatus};
use orbit_types::workflow::{
    DeliveryRefusal, PR_COMPLETION_MUTATION_STARTED_EVENT, PR_COMPLETION_MUTATION_UNSENT_EVENT,
    PrCompletionMutationUnsent, UNMET_CRITERIA_HELD_EVENT, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT,
    UNMET_CRITERIA_REPORTED_EVENT, pr_completion_has_mutation_provenance,
};

use super::owed_evidence::{bubblewrap_coverage, notes, seed_bubblewrap_report};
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

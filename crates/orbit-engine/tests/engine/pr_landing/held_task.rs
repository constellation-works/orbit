//! A hold set while a delivery runs stops every merge the delivery's own run
//! sends, whichever of its tasks carries the hold.

use orbit_types::workflow::pr_completion_has_merge_provenance;

use super::*;
use crate::held_fixture::{LastRead, assert_no_hold_text};

const PEER_TASK: &str = "ORB-PEER";

fn set_hold(host: &DeliveryHost, id: &str, held: bool) {
    locked(&host.tasks).get_mut(id).unwrap().hold = held.then(crate::held_fixture::hold);
}

fn assert_held(error: &OrbitError) {
    assert!(
        matches!(
            error,
            OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::TaskHeld,
                ..
            }
        ),
        "{error}"
    );
}

#[test]
fn a_held_completion_sends_no_merge_until_the_hold_is_released() {
    isolated(
        "held_task::a_held_completion_sends_no_merge_until_the_hold_is_released",
        |sandbox| {
            let (fx, host) = fx_host(sandbox);
            open_for_completion(&fx, &host);
            set_hold(&host, TASK_ID, true);
            let error = complete_with_logical_clock(&host, &fx.complete_input()).unwrap_err();
            assert_held(&error);
            assert!(fx.merge_requests().is_empty());
            assert_eq!(host.status(TASK_ID), TaskStatus::Review);

            set_hold(&host, TASK_ID, false);
            complete_with_logical_clock(&host, &fx.complete_input()).expect("released");
            assert_eq!(fx.merge_requests(), squash(&fx.candidate));
        },
    );
}

#[test]
fn a_batch_with_one_held_task_sends_no_merge() {
    isolated(
        "held_task::a_batch_with_one_held_task_sends_no_merge",
        |sandbox| {
            let (fx, host) = fx_host(sandbox);
            approve_batch(&fx, &host);
            let mut peer = host.task(TASK_ID);
            peer.id = PEER_TASK.into();
            locked(&host.tasks).insert(PEER_TASK.into(), peer);
            set_hold(&host, PEER_TASK, true);
            assert_held(&action_err(&host, "git_merge", &batch_merge_input(&fx)));
            assert!(fx.merge_requests().is_empty());

            // A bare `no-drain` tag only keeps drains away.
            set_hold(&host, PEER_TASK, false);
            locked(&host.tasks).get_mut(PEER_TASK).unwrap().tags = vec!["no-drain".into()];
            action_ok(&host, "git_merge", &batch_merge_input(&fx));
            assert_eq!(fx.merge_requests(), squash(&fx.candidate));
        },
    );
}

fn refuses_at_the_last_read_and_goes_on_later(sandbox: &Path, last: LastRead) {
    let (fx, host) = fx_host(sandbox);
    open_for_completion(&fx, &host);
    *locked(&host.at_intent) = Some(last);
    let error = complete_with_logical_clock(&host, &fx.complete_input()).unwrap_err();
    assert_held(&error);
    assert!(fx.merge_requests().is_empty(), "{last:?}");
    assert!(
        !pr_completion_has_merge_provenance(&host.history(TASK_ID)),
        "{last:?}: the recorded attempt is proven unsent"
    );

    *locked(&host.task_unreadable) = false;
    set_hold(&host, TASK_ID, false);
    complete_with_logical_clock(&host, &fx.complete_input()).expect("the task is free");
    assert_eq!(fx.merge_requests(), squash(&fx.candidate), "{last:?}");
}

#[test]
fn a_completion_held_at_the_last_read_sends_nothing_and_goes_on_later() {
    isolated(
        "held_task::a_completion_held_at_the_last_read_sends_nothing_and_goes_on_later",
        |sandbox| refuses_at_the_last_read_and_goes_on_later(sandbox, LastRead::Held),
    );
}

#[test]
fn a_completion_whose_task_is_unreadable_at_the_last_read_goes_on_later() {
    isolated(
        "held_task::a_completion_whose_task_is_unreadable_at_the_last_read_goes_on_later",
        |sandbox| refuses_at_the_last_read_and_goes_on_later(sandbox, LastRead::Unreadable),
    );
}

#[test]
fn the_text_of_a_hold_reaches_no_pull_request_and_no_commit() {
    isolated(
        "held_task::the_text_of_a_hold_reaches_no_pull_request_and_no_commit",
        |sandbox| {
            let (fx, host) = fx_host(sandbox);
            // The hold stands from before the pull request opens to its merge.
            set_hold(&host, TASK_ID, true);
            open_for_completion(&fx, &host);
            let error = complete_with_logical_clock(&host, &fx.complete_input()).unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(&crate::held_fixture::hold().reason),
                "Orbit itself names the reason: {error}"
            );
            set_hold(&host, TASK_ID, false);
            complete_with_logical_clock(&host, &fx.complete_input()).expect("released");

            let payloads = host.pr_create_payloads();
            assert!(!payloads.is_empty());
            for payload in payloads {
                assert_no_hold_text("new pull request", &payload.to_string());
            }
            let sent = fx.forge_state("arguments").unwrap();
            assert!(sent.contains("merge"), "{sent}");
            assert_no_hold_text("GitHub request", &sent);
            assert_no_hold_text("commits", &fx.git(&["log", "--all", "--format=%B"]));
        },
    );
}

#[test]
fn resumed_single_pr_checks_the_pin_holds_and_review() {
    isolated(
        "held_task::resumed_single_pr_checks_the_pin_holds_and_review",
        |sandbox| {
            for case in [
                "bound-missing",
                "token",
                "pin",
                "review",
                "standing",
                "history",
                "clear",
                "cycle",
                "missing",
                "missing-execution",
            ] {
                let (fx, mut host) = fx_approved_batch(sandbox);
                assert_eq!(host.task(TASK_ID).github_pr_number(), Some(PR_NUMBER));
                let child = "jrun-child";
                let mut state = held_pr_state(&fx, &host, child, json!({"task_ids": [TASK_ID]}));
                if case == "history" {
                    locked(&host.tasks)
                        .get_mut(TASK_ID)
                        .unwrap()
                        .tags
                        .push("lose-history".into());
                } else {
                    retry_after_interruption(&host, child);
                }
                if matches!(case, "cycle" | "missing") {
                    let parent = if case == "cycle" { child } else { "absent" };
                    locked(&host.runs)
                        .get_mut("jrun-interrupted")
                        .unwrap()
                        .retry_source_run_id = Some(parent.into());
                }
                let mut request = fx.complete_input();
                request["run_id"] = json!(child);
                if matches!(case, "bound-missing" | "token") {
                    host.admitted_run = Some(child.into());
                    // The dispatch input may carry a worktree token instead
                    // of the host's execution identity.
                    request["run_id"] = json!("worktree-token");
                }
                if case == "bound-missing" {
                    locked(&host.runs).clear();
                } else if case == "missing-execution" {
                    locked(&host.runs).remove(child);
                }
                if !matches!(case, "pin" | "token") {
                    state.pipeline["push"]["local_sha"] = json!(fx.candidate);
                }
                locked(&host.run_states).insert(RUN_ID.into(), state);
                if case == "standing" {
                    host.set_completion_hold_rules(vec![
                        orbit_types::workflow::CompletionHoldRule {
                            name: Some("all-files".into()),
                            paths: vec!["**".into()],
                            ..Default::default()
                        },
                    ]);
                    complete_with_logical_clock(&host, &fx.complete_input()).unwrap();
                    host.set_completion_hold_rules(vec![]);
                    assert!(
                        orbit_types::workflow::current_completion_hold(
                            host.status(TASK_ID),
                            &host.history(TASK_ID)
                        )
                        .is_some()
                    );
                }
                if case == "review" {
                    locked(&host.tasks)
                        .get_mut(TASK_ID)
                        .unwrap()
                        .tags
                        .push("change-at-intent".into());
                }
                let result = complete_with_logical_clock(&host, &request);
                if case == "clear" {
                    result.unwrap();
                    assert_eq!(fx.merge_requests(), squash(&fx.candidate));
                } else {
                    let expected = if case == "history" {
                        assert!(!pr_completion_has_merge_provenance(&host.history(TASK_ID)));
                        assert!(host.task(TASK_ID).tags.iter().any(|t| t == "history-lost"));
                        DeliveryRefusal::TaskHeld
                    } else if case == "standing" {
                        DeliveryRefusal::CompletionHeld
                    } else {
                        DeliveryRefusal::EvidenceStale
                    };
                    assert!(
                        matches!(
                            &result,
                            Err(OrbitError::DeliveryRefused { refusal, .. }) if *refusal == expected
                        ),
                        "{case}: {result:?}"
                    );
                    if case == "review" {
                        assert!(
                            host.task(TASK_ID)
                                .tags
                                .iter()
                                .any(|tag| tag == "stale-review")
                        );
                        assert!(!pr_completion_has_merge_provenance(&host.history(TASK_ID)));
                    }
                    assert!(fx.merge_requests().is_empty());
                }
            }
        },
    );
}

#[test]
fn batch_completion_rule_records_every_unfinished_member() {
    isolated(
        "held_task::batch_completion_rule_records_every_unfinished_member",
        |sandbox| {
            let (fx, host) = fx_approved_batch(sandbox);
            for (id, status) in [
                (PEER_TASK, TaskStatus::InProgress),
                ("done", TaskStatus::Done),
            ] {
                let mut task = host.task(TASK_ID);
                task.id = id.into();
                task.status = status;
                locked(&host.tasks).insert(id.into(), task);
            }
            host.set_completion_hold_rules(vec![orbit_types::workflow::CompletionHoldRule {
                paths: vec!["**".into()],
                ..Default::default()
            }]);
            let err = merge_err(&fx, &host);
            assert!(
                matches!(
                    err,
                    OrbitError::DeliveryRefused {
                        refusal: DeliveryRefusal::CompletionHeld,
                        ..
                    }
                ),
                "{err}"
            );
            for id in [TASK_ID, PEER_TASK, "done"] {
                assert_eq!(
                    host.history(id)
                        .iter()
                        .any(|entry| entry.event == orbit_types::workflow::COMPLETION_HELD_EVENT),
                    id != "done",
                    "{id}"
                );
            }
            assert!(fx.merge_requests().is_empty());
        },
    );
}

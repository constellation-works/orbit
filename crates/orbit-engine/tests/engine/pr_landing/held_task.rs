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
            peer.job_run_id = Some("another-run".into());
            locked(&host.tasks).insert(PEER_TASK.into(), peer);
            locked(&host.runs).get_mut(RUN_ID).unwrap().input =
                Some(json!({"task_ids": [TASK_ID, PEER_TASK]}));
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

#[test]
fn a_malformed_recorded_reference_is_unread_and_not_held() {
    isolated(
        "held_task::a_malformed_recorded_reference_is_unread_and_not_held",
        |sandbox| {
            let (fx, host) = fx_host(sandbox);
            approve_batch(&fx, &host);
            set_hold(&host, TASK_ID, true);
            let held = action_err(&host, "git_merge", &batch_merge_input(&fx));
            assert_held(&held);
            assert_eq!(orbit_engine::unread_merge_refusal(&held), None, "{held}");

            // Free again, and the run also records a reference that is no
            // task ID and holds the separator of a refusal's detail.
            set_hold(&host, TASK_ID, false);
            locked(&host.runs).get_mut(RUN_ID).unwrap().input =
                Some(json!({"task_ids": [TASK_ID, "follow up: docs"]}));
            let unread = action_err(&host, "git_merge", &batch_merge_input(&fx));
            assert_held(&unread);
            assert!(
                orbit_engine::unread_merge_refusal(&unread)
                    .is_some_and(|detail| detail.contains("follow up: docs could not be read")),
                "{unread}"
            );
            assert!(fx.merge_requests().is_empty());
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

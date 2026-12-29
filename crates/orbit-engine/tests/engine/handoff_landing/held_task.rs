//! A hold set while an owner landing runs stops its merge, costs it no attempt
//! and leaves everything else about the landing as it was.

use orbit_types::workflow::handoff::LandingStopEvidence;

use super::*;

const GATE: LandingWaitGate = LandingWaitGate::TaskHeld;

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
    let text = error.to_string();
    for part in [
        "Wait for the release",
        "the release is out",
        "orbit-lt",
        "orbit task update T1 --release-hold",
    ] {
        assert!(text.contains(part), "{part}: {text}");
    }
}

fn gate_of(evidence: &str) -> Option<LandingWaitGate> {
    let LandingStopEvidence::OwnerRefusal(refusal) = LandingStopEvidence::parse(evidence) else {
        panic!("a typed refusal: {evidence}");
    };
    refusal.waiting_gate
}

#[test]
fn a_held_pull_request_landing_merges_once_the_hold_is_released() {
    let (_sandbox, forge, head, _) = forge_fixture(false, false);
    forge.job(&head, passed(1, 11));
    // Set, set again right after a release, then released for good.
    for _ in 0..2 {
        forge.with_state(|s| s.held = true);
        assert_held(&land_now(&forge).expect_err("a held task does not merge"));
        assert_eq!(gate_of(&forge.last_evidence()), Some(GATE));
        assert_not_sent(&forge, NO_RERUN_UPDATE_OR_MERGE, "held");
        assert!(!orbit_engine::landing_wait_gate_cleared(&forge, &forge.context, GATE).unwrap());
        forge.with_state(|s| s.held = false);
        assert!(orbit_engine::landing_wait_gate_cleared(&forge, &forge.context, GATE).unwrap());
    }
    assert_landed(land_now(&forge), "released");
    assert_eq!(forge.sent("pr.merge").len(), 1);
}

#[test]
fn a_released_landing_still_refuses_a_check_that_turned_red() {
    let (_sandbox, forge, head, base) = forge_fixture(false, false);
    forge.job(&head, passed(1, 11));
    forge.job(&base, passed(2, 21));
    forge.with_state(|s| s.held = true);
    assert_held(&land_now(&forge).expect_err("held"));
    forge.with_state(|s| s.held = false);
    forge.job(&head, failed(1, 12, CANDIDATE_ERROR));
    forge.set_after_rerun(failed(1, 13, CANDIDATE_ERROR));
    land_now(&forge).expect_err("a red check refuses the merge");
    assert_not_sent(&forge, &["pr.merge"], "red check");
}

#[test]
fn a_task_that_cannot_be_read_does_not_merge() {
    let (_sandbox, forge, head, _) = forge_fixture(false, false);
    forge.job(&head, passed(1, 11));
    forge.with_state(|s| s.task_unreadable = true);
    let error = land_now(&forge).expect_err("nothing shows that the task is free");
    assert!(error.to_string().contains("task record"), "{error}");
    assert_not_sent(&forge, &["pr.merge"], "unreadable task");
}

#[test]
fn a_held_local_landing_leaves_the_branch_and_records_no_intent() {
    crate::git_fixture::isolated(
        module_path!(),
        "a_held_local_landing_leaves_the_branch_and_records_no_intent",
        || {
            let (_sandbox, host) = owner_fixture();
            let base = git_rev(&host.repo, "main");
            host.held.store(true, Ordering::SeqCst);
            assert_held(&land(&host).expect_err("a held candidate stays"));
            assert_eq!(git_rev(&host.repo, "main"), base);
            assert!(host.intents.lock().unwrap().is_empty());
            assert_eq!(host.last_step(), Some(STOP));

            host.held.store(false, Ordering::SeqCst);
            assert_landed(land(&host), "released");
            assert_eq!(
                git_rev(&host.repo, "main"),
                host.context.candidate.candidate.commit
            );
        },
    );
}

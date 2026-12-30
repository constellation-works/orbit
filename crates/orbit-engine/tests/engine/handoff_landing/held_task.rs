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
fn unreadable_before_intent_waits_for_a_fresh_landing() {
    let (_sandbox, forge, head, _) = forge_fixture(false, false);
    forge.job(&head, passed(1, 11));
    forge.with_state(|s| s.task_unreadable = true);
    assert_waits(
        &land_now(&forge).expect_err("unreadable"),
        LastRead::Unreadable,
    );
    assert_eq!(gate_of(&forge.last_evidence()), Some(GATE));
    assert_not_sent(&forge, NO_RERUN_UPDATE_OR_MERGE, "unreadable");
    forge.with_state(|s| s.task_unreadable = false);
    assert_landed(land_now(&forge), "readable");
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

/// A stop that waits for the hold question to be answered: held by a hold, or
/// by a task nobody could read.
fn assert_waits(error: &OrbitError, last: LastRead) {
    match last {
        LastRead::Held => assert_held(error),
        LastRead::Unreadable => assert!(
            matches!(
                error,
                OrbitError::DeliveryRefused {
                    refusal: DeliveryRefusal::TaskHeld,
                    message,
                    ..
                } if message.contains("could not be read")
            ),
            "{error}"
        ),
    }
}

#[test]
fn a_task_held_or_unreadable_at_the_last_read_sends_no_merge_and_lands_later() {
    for last in LastRead::ALL {
        let (_sandbox, forge, head, _) = forge_fixture(false, false);
        forge.job(&head, passed(1, 11));
        forge.with_state(|s| s.at_intent = Some(last));
        assert_waits(&land_now(&forge).expect_err("nothing merges"), last);
        assert_not_sent(&forge, NO_RERUN_UPDATE_OR_MERGE, "refused at the last read");
        assert_eq!(gate_of(&forge.last_evidence()), Some(GATE), "{last:?}");
        let settled: Vec<_> = forge
            .updates
            .lock()
            .unwrap()
            .iter()
            .filter_map(|update| match &update.step {
                ResolveIntent { merged, .. } => Some(*merged),
                _ => None,
            })
            .collect();
        assert_eq!(
            settled,
            [false],
            "{last:?}: the intent is settled as unsent"
        );

        forge.with_state(|s| {
            s.held = false;
            s.task_unreadable = false;
        });
        assert_landed(land_now(&forge), "the task is free");
        assert_eq!(forge.sent("pr.merge").len(), 1, "{last:?}");
        for (operation, input) in forge.ops.lock().unwrap().iter() {
            crate::held_fixture::assert_no_hold_text(operation, &input.to_string());
        }
    }
}

#[test]
fn a_local_landing_refused_at_the_last_read_leaves_the_branch_and_withdraws_its_intent() {
    crate::git_fixture::isolated(
        module_path!(),
        "a_local_landing_refused_at_the_last_read_leaves_the_branch_and_withdraws_its_intent",
        || {
            for last in LastRead::ALL {
                let (_sandbox, host) = owner_fixture();
                let base = git_rev(&host.repo, "main");
                *host.at_intent.lock().unwrap() = Some(last);
                assert_waits(&land(&host).expect_err("nothing lands"), last);
                assert_eq!(git_rev(&host.repo, "main"), base, "{last:?}");
                assert!(host.intents.lock().unwrap().is_empty(), "{last:?}");
                assert_eq!(host.last_step(), Some(STOP));
                assert!(
                    host.steps
                        .lock()
                        .unwrap()
                        .iter()
                        .any(|step| matches!(step, ResolveIntent { merged: false, .. })),
                    "{last:?}: the intent is settled as unsent"
                );

                host.held.store(false, Ordering::SeqCst);
                host.unreadable.store(false, Ordering::SeqCst);
                assert_landed(land(&host), "the task is free");
                assert_eq!(
                    git_rev(&host.repo, "main"),
                    host.context.candidate.candidate.commit
                );
            }
        },
    );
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

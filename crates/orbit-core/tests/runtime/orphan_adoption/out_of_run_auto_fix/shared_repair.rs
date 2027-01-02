//! Pull requests that fail a required check the same way share one repair:
//! the host admits the first and answers every other one with it, until it
//! lands or ends. An `--auto-fix` drain pass leaves a waiting head alone
//! meanwhile.

use orbit_core::test_support::EngineHost;
use orbit_engine::{PrAutoFixAdmission, PrAutoFixRequest, ReviewGate};
use orbit_types::workflow::{
    PR_AUTO_FIX_SHARED_REPAIR_EVENT, PrAutoFixDecision, PrAutoFixFailedCheck, PrAutoFixHeadFailure,
    PrAutoFixSharedRepair, PrAutoFixSharedRepairHold, pr_auto_fix_attempts, pr_auto_fix_leads,
};

use super::*;

const CHECK: &str = "Check / Clippy / Test";

/// A delivery of `leaf`'s pull request that is running now.
fn watching(fx: &Fixture, leaf: &Leaf) -> String {
    let input = json!({"task_ids": [leaf.task], "completion": "review", "auto_fix": true});
    let run = fx
        .jobs
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), Some(input.clone()), None)
        .unwrap()
        .run_id;
    let state = PipelineState::new(run.clone(), "task_pr_pipeline".into(), input);
    fx.jobs.write_run_state(&run, &state).unwrap();
    fx.mark_running(&run);
    run
}

fn request(leaf: &Leaf, run: &str, outside_candidate: bool) -> PrAutoFixRequest {
    PrAutoFixRequest {
        run_id: run.into(),
        task_ids: vec![leaf.task.clone()],
        pr_number: leaf.number.to_string(),
        head_sha: PUBLISHED.into(),
        blocker: PrAutoFixBlocker::FailedChecks,
        allowed_crews: Value::Null,
        failure: Some(PrAutoFixHeadFailure {
            pr_number: leaf.number.to_string(),
            failed_head: PUBLISHED.into(),
            base_branch: Some("main".into()),
            run_id: run.into(),
            checks: vec![PrAutoFixFailedCheck {
                check: CHECK.into(),
                step: "cargo deny".into(),
                signature: "error[unsound]: potential undefined behavior".into(),
            }],
            outside_candidate,
        }),
        landed_repair_applied: false,
    }
}

fn ask(fx: &Fixture, request: &PrAutoFixRequest) -> PrAutoFixAdmission {
    EngineHost::new(&fx.runtime)
        .with_run_id(&request.run_id)
        .admit_pr_auto_fix(request)
        .unwrap()
}

fn assert_admitted(answer: &PrAutoFixAdmission) {
    assert!(
        matches!(
            answer,
            PrAutoFixAdmission::Decided {
                decision: PrAutoFixDecision::Admit(_),
                ..
            }
        ),
        "{answer:?}"
    );
}

/// The hold `answer` waits under, which must name `leader`.
fn waits_for(answer: PrAutoFixAdmission, leader: &Leaf, run: &str) -> PrAutoFixSharedRepairHold {
    let PrAutoFixAdmission::Shared(PrAutoFixSharedRepair::Wait(hold)) = answer else {
        panic!("expected a wait: {answer:?}");
    };
    assert_eq!(hold.leader.pr_number, leader.number.to_string());
    assert_eq!(
        (&hold.leader.task_id, hold.leader.run_id.as_str()),
        (&leader.task, run)
    );
    hold
}

fn record_hold(fx: &Fixture, leaf: &Leaf, hold: PrAutoFixSharedRepairHold) {
    let mut entry = history_entry(PR_AUTO_FIX_SHARED_REPAIR_EVENT, hold.history_note());
    entry.decision = Some(TaskDecision::PrAutoFixSharedRepair(hold));
    append_history(&fx.runtime, &leaf.task, vec![entry]);
}

fn attempts(fx: &Fixture, leaf: &Leaf) -> usize {
    let history = task::get_task_history(fx.runtime.stored(), &leaf.task).unwrap();
    pr_auto_fix_attempts(&history, &leaf.number.to_string())
        .unwrap()
        .len()
}

#[test]
fn one_pull_request_repairs_a_shared_failure_and_one_waiter_takes_over() {
    let fx = fixture();
    let [first, second, third, own] =
        [201, 202, 203, 204].map(|number| fx.stopped_leaf(number, "review", Shelf::Review));
    let runs = [&first, &second, &third, &own].map(|leaf| watching(&fx, leaf));

    // The admission and the failure others compare with are one record.
    assert_admitted(&ask(&fx, &request(&first, &runs[0], true)));
    let history = task::get_task_history(fx.runtime.stored(), &first.task).unwrap();
    assert_eq!(pr_auto_fix_leads(&first.task, &history).len(), 1);

    for (leaf, run) in [(&second, &runs[1]), (&third, &runs[2])] {
        let hold = waits_for(ask(&fx, &request(leaf, run, true)), &first, &runs[0]);
        record_hold(&fx, leaf, hold);
        assert_eq!(attempts(&fx, leaf), 0, "waiting spends no repair");
    }
    // A failure that cites a file its own candidate changed is never shared.
    assert_admitted(&ask(&fx, &request(&own, &runs[3], false)));

    // The leader ends without landing: whoever asks first repairs, the other
    // waits for it.
    fx.finish(&runs[0], JobRunState::Failed);
    assert_admitted(&ask(&fx, &request(&third, &runs[2], true)));
    let hold = waits_for(
        ask(&fx, &request(&second, &runs[1], true)),
        &third,
        &runs[2],
    );
    record_hold(&fx, &second, hold.clone());
    assert_eq!((attempts(&fx, &second), attempts(&fx, &third)), (0, 1));

    // The new leader lands: the waiting head needs its base, not a repair.
    apply_update(
        &fx.runtime,
        &third.task,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    );
    let mut held = request(&second, &runs[1], true);
    assert_eq!(
        ask(&fx, &held),
        PrAutoFixAdmission::Shared(PrAutoFixSharedRepair::Landed(hold))
    );
    assert_eq!(attempts(&fx, &second), 0);
    // A head that base does not fix is repaired like any other.
    held.landed_repair_applied = true;
    assert_admitted(&ask(&fx, &held));
}

#[test]
fn a_pass_leaves_a_waiting_head_alone_until_its_leader_ends() {
    let fx = fixture();
    let leader = fx.stopped_leaf(211, "review", Shelf::Review);
    let leading = watching(&fx, &leader);
    assert_admitted(&ask(&fx, &request(&leader, &leading, true)));
    let waiting = fx.stopped_leaf(212, "review", Shelf::Review);
    fx.blocked(&waiting, PUBLISHED, BOT, false, &[CHECK]);
    // Its run asked while it was live; the fixture's has ended by now, so the
    // question is not bound to it.
    let answer = EngineHost::new(&fx.runtime)
        .admit_pr_auto_fix(&request(&waiting, &waiting.run, true))
        .unwrap();
    let hold = waits_for(answer, &leader, &leading);
    record_hold(&fx, &waiting, hold.clone());
    let drain = fx.drain();

    let pass = fx.pass(&drain, "review", true);
    assert_skip_with(
        &pass,
        &waiting.task,
        "shared_repair",
        &["pull request #211"],
    );
    fx.assert_not_resumed(&waiting);

    // The leader's run ended, so the head is handed back.
    fx.finish(&leading, JobRunState::Failed);
    let pass = fx.pass(&drain, "review", true);
    assert_started(&pass, &waiting.task);

    // That run found another leader, waited and ended. It repaired nothing,
    // so its start does not keep the head from a later one.
    let resumed = fx.retries(&waiting.run)[0].run_id.clone();
    record_hold(
        &fx,
        &waiting,
        PrAutoFixSharedRepairHold {
            run_id: resumed.clone(),
            ..hold
        },
    );
    fx.hold(&resumed, 4, "delivery_base_checks_pending", "shared_repair");
    let pass = fx.pass(&drain, "review", true);
    assert_started(&pass, &waiting.task);
    let started = fx.retries(&waiting.run).len() + fx.retries(&resumed).len();
    assert_eq!(started, 2, "{pass}");
}

#[test]
fn a_pass_does_not_skip_a_head_whose_shared_repair_hold_was_superseded() {
    let fx = fixture();
    let leader = fx.stopped_leaf(213, "review", Shelf::Review);
    let leading = watching(&fx, &leader);
    assert_admitted(&ask(&fx, &request(&leader, &leading, true)));
    let waiting = fx.stopped_leaf(214, "review", Shelf::Review);
    fx.blocked(&waiting, PUBLISHED, BOT, false, &[CHECK]);
    let answer = EngineHost::new(&fx.runtime)
        .admit_pr_auto_fix(&request(&waiting, &waiting.run, true))
        .unwrap();
    let hold = waits_for(answer, &leader, &leading);
    record_hold(&fx, &waiting, hold);
    let drain = fx.drain();

    // While the hold stands and the leader is live, the pass skips the head.
    let pass = fx.pass(&drain, "review", true);
    assert_skip_with(
        &pass,
        &waiting.task,
        "shared_repair",
        &["pull request #213"],
    );
    fx.assert_not_resumed(&waiting);

    // An admission recorded after the hold supersedes it even while the
    // leader's run is still live.
    fx.record_attempts(&waiting, PUBLISHED, &waiting.run, 1);
    let pass = fx.pass(&drain, "review", true);
    assert_started(&pass, &waiting.task);
}

//! Closing a task whose claim another machine holds. The dashboard's close
//! names what the owner recorded and the supported next step. It never tells
//! the operator to stop a run that already handed off, and it changes nothing.

use super::*;

crate::scenario_table!(
    close_refusal,
    closing_a_merged_handoff_owing_a_criterion_names_the_hold_and_its_missing_proof,
    closing_a_merged_handoff_with_nothing_owed_names_the_settlement_that_completes_it,
    closing_under_each_claim_state_says_only_what_the_owner_recorded
);

/// Phrases that send the operator to stop work.
const STOP_ADVICE: [&str; 3] = ["Stop the claimed run", "cancel it", "orbit run cancel"];

/// The dashboard's close of `task` as `target`: a preview when `confirmed` is
/// false, else the confirmed attempt that names no run to stop.
fn close(fx: &Fixture, task: &str, target: TaskStatus, confirmed: bool) -> Result<(), OrbitError> {
    let request = serde_json::from_value(json!({
        "expected_status": fx.status(task),
        "status": target,
        "review_approval": target == Done,
        "confirmed_runs": confirmed.then(Vec::<String>::new),
    }))
    .unwrap();
    task::exec(
        &orbit_core::composition::core_for_session(
            fx.runtime.clone(),
            orbit_core::app::Session::new(true),
        ),
        task::Command::dashboard(task::DashboardWrite {
            verb: "close",
            target_id: Some(task.to_string()),
            caller: None,
            role: Some("dashboard".into()),
            model: None,
            detail: json!({}),
            origin: orbit_core::app::DashboardOrigin::default(),
            action: task::DashboardAction::Close {
                id: task.to_string(),
                request,
            },
        }),
    )
    .map(|_| ())
}

/// Everything a refused close must leave alone.
fn recorded(fx: &Fixture, task: &str) -> impl PartialEq + std::fmt::Debug {
    let rt = fx.runtime.stored();
    (
        task::get_task(rt, task).unwrap(),
        task::get_task_history(rt, task).unwrap(),
        serde_json::to_value(task::inspect_task_execution_claims(rt, task).unwrap())
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .map(|claim| (claim["claim"].clone(), claim["updated_at"].clone()))
            .collect::<Vec<_>>(),
        landing::landing_attempts(rt).unwrap(),
        landing_start_requests(rt).unwrap(),
    )
}

/// The preview and the confirmed close both refuse with the same message and
/// change nothing.
fn refused(fx: &Fixture, task: &str, target: TaskStatus, case: &str) -> String {
    let before = recorded(fx, task);
    let [preview, confirmed] = [false, true].map(|confirmed| {
        close(fx, task, target, confirmed)
            .expect_err(case)
            .to_string()
    });
    assert_eq!(preview, confirmed, "{case}");
    assert!(recorded(fx, task) == before, "{case}: nothing is written");
    preview
}

/// Merge `handoff`'s exact candidate as pull request `number` outside Orbit. A
/// stopped handoff has a real candidate, so its merge is a real commit on the
/// landing branch of the owner's `origin`, which settlement fetches.
fn merge_outside(fx: &Fixture, handoff: &Handoff, authority: Authority, number: u64) {
    fx.merge(number, &handoff.task, "alice", LANDING);
    if authority != Authority::Stopped {
        return;
    }
    let candidate = accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id)
        .unwrap()
        .handoff
        .candidate
        .candidate
        .commit;
    let repo = fx.runtime.base().paths().repo_root.clone();
    let remote = fx._root.path().join("remote.git");
    let origin = remote.to_str().unwrap();
    settlement_git(&repo, &["clone", "-q", "--bare", ".", origin]);
    settlement_git(&repo, &["remote", "add", "origin", origin]);
    let merge = commit_tree(
        &remote,
        &tree_of(&remote, &candidate),
        &[LANDING],
        "external squash merge",
    );
    update_ref(&remote, &format!("refs/heads/{LANDING}"), &merge);
    update_ref(&remote, &format!("refs/pull/{number}/head"), &candidate);
    let mut forge = fx.forge.0.lock().unwrap();
    (forge.recent[0].head_sha, forge.recent[0].merge_commit) = (candidate, merge);
}

fn closing_a_merged_handoff_owing_a_criterion_names_the_hold_and_its_missing_proof() {
    let fx = Fixture::new();
    *fx.handoff_unmet_criteria.borrow_mut() = Some(
        serde_json::from_value(json!([{
            "criterion": 2,
            "status": "partial",
            "reason": "the Linux run of the named test was not observed",
            "owed_to": "base_ci",
        }]))
        .unwrap(),
    );
    let handoff = fx.handed_off(4970, Authority::Stopped);
    let task = handoff.task.as_str();

    let unmerged = refused(&fx, task, Done, "stopped, not merged");
    has_all(
        &unmerged,
        &[
            "#4970 has not merged",
            "retry-handoff",
            "criterion 2 (partial, owed to base_ci)",
        ],
        "stopped, not merged",
    );
    // Accepting the shortfall would complete work that never landed.
    has_none(&unmerged, &["--status done"], "stopped, not merged");

    merge_outside(&fx, &handoff, Authority::Stopped, 4970);
    assert!(fx.settle_all().is_empty(), "the owed criterion holds");

    let case = "stopped, merged, criterion owed";
    let message = refused(&fx, task, Done, case);
    let recover = format!(
        "orbit task recover-claim {} --phase handed_off --status done",
        handoff.claim_id
    );
    has_all(
        &message,
        &[
            "follower already handed off pull request #4970, so there is no run to stop",
            &format!("#4970 merged into {LANDING} as "),
            "criterion 2 partial",
            "Still missing: criterion 2 (partial, owed to base_ci): the Linux run",
            &recover,
        ],
        case,
    );
    has_none(&message, &STOP_ADVICE, case);
    has_none(&message, &["drain", "approve the task"], case);
    review_handed_off(&fx, &handoff, case);

    let archive = refused(&fx, task, TaskStatus::Archived, "archiving the handoff");
    has_all(
        &archive,
        &["To close the task as archived", "--status archived"],
        "archiving the handoff",
    );
    has_none(&archive, &STOP_ADVICE, "archiving the handoff");

    // The recovery the message names is one the owner accepts.
    recover_claim_as_operator(
        &fx.runtime,
        &handoff.claim_id,
        "handed_off",
        Done,
        "operator",
        "the Linux run passed on the merge commit",
        ("operator-recover", "close-refusal"),
    )
    .expect("the named recovery succeeds");
    fx.assert_status(task, Done, "recovered");
}

fn closing_a_merged_handoff_with_nothing_owed_names_the_settlement_that_completes_it() {
    for authority in [Authority::Stopped, Authority::Revoked] {
        let case = format!("{authority:?}, nothing owed");
        // The delivery lands on the workspace base, as a follower's does.
        let fx = Fixture::with_config(
            "[workflow]\nbase_branch = \"release-landing\"\ndistributed_completion = \"done\"\n",
        );
        let handoff = fx.handed_off(4971, authority);
        let task = handoff.task.as_str();
        merge_outside(&fx, &handoff, authority, 4971);

        let message = refused(&fx, task, Done, &case);
        has_all(
            &message,
            &[
                &format!("#4971 merged into {LANDING} as "),
                &format!("orbit task settle-merged {task}"),
            ],
            &case,
        );
        has_none(&message, &STOP_ADVICE, &case);
        has_none(&message, &["criterion"], &case);

        fx.set_forge_down(true);
        let unread = refused(&fx, task, Done, "the forge is unreadable");
        has_all(
            &unread,
            &[
                "could not check whether #4971 merged",
                "If it has, `orbit task settle-merged",
            ],
            "the forge is unreadable",
        );
        fx.set_forge_down(false);

        assert_eq!(fx.settle_one(task).pr_number, 4971, "{case}");
        fx.assert_done(task, &case);
    }
}

fn closing_under_each_claim_state_says_only_what_the_owner_recorded() {
    type Seed = fn(&Fixture) -> String;
    // (state, seed, what the message says, whether it may point at a run)
    let cases: [(&str, Seed, &[&str], bool); 9] = [
        (
            "a bound run elsewhere",
            |fx| fx.bound_claim(4972, LANDING, true).0,
            &[
                "run leaf-4972 on follower holds its claim (phase running",
                "cannot see whether that run is still working",
                "--phase running --status blocked",
            ],
            true,
        ),
        (
            "a claim with no bound run",
            |fx| {
                let task = fx.add_task("Unbound claim", InProgress, &[]);
                fx.claim_with_phase(&task, "unbound", "claimed");
                task
            },
            &[
                "machine-1 holds its claim (phase claimed",
                " UTC) and has bound no run to it, so whether work started is unknown",
                "--phase claimed --status blocked",
            ],
            false,
        ),
        (
            "a claim waiting for repair",
            |fx| {
                let task = fx.add_task("Repair pending", InProgress, &[]);
                fx.claim_with_phase(&task, "repair", "repair_pending");
                task
            },
            &[
                "waits for a repair run",
                "--phase repair_pending --status blocked",
            ],
            false,
        ),
        (
            "a handoff awaiting approval",
            |fx| fx.handed_off(4973, Authority::Unapproved).task,
            &["awaits completion approval"],
            false,
        ),
        (
            "a landing under way",
            |fx| fx.handed_off(4974, Authority::Authorized).task,
            &["holds completion authority", "landing job completes it"],
            false,
        ),
        (
            "a revoked handoff whose landing job still runs",
            |fx| fx.handed_off(4975, Authority::RevokedWhileDispatched).task,
            &["an owner landing job still carries its revoked handoff"],
            false,
        ),
        (
            "an unresolved merge",
            |fx| {
                let handoff = fx.handed_off(4977, Authority::Authorized);
                let accepted =
                    accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id).unwrap();
                let operator = ClaimInvocation::trusted_operator(
                    handoff.task.clone(),
                    handoff.claim_id.clone(),
                    "operator".into(),
                )
                .with_handoff_observation(obs(
                    &accepted.handoff.candidate,
                    accepted.required_commands,
                    Some(COMPLETION_POLICY),
                ));
                task::mutate_execution_claim(
                    fx.runtime.host(),
                    Some(&operator),
                    "intent",
                    &ClaimMutation::MergeIntent {
                        intent_id: "merge-4977".into(),
                        resolved: false,
                        evidence: "merge requested, no answer".into(),
                    },
                )
                .expect("the owner records the merge intent");
                handoff.task
            },
            &["unresolved merge", "Reconcile its landing"],
            false,
        ),
        (
            "a revoked handoff",
            |fx| fx.handed_off(4976, Authority::Revoked).task,
            &["an operator revoked its handoff's completion authority"],
            false,
        ),
        (
            "a handed-off claim with no accepted handoff",
            |fx| {
                let task = fx.add_task("Missing handoff", Review, &[]);
                fx.claim_with_phase(&task, "missing", "handed_off");
                task
            },
            &["it has no accepted handoff"],
            false,
        ),
    ];
    for (case, seed, says, names_a_run) in cases {
        let fx = Fixture::new();
        let task = seed(&fx);
        let message = refused(&fx, &task, Done, case);
        has_all(&message, says, case);
        has_none(&message, &["Stop the claimed run", "is live"], case);
        if !names_a_run {
            has_none(&message, &STOP_ADVICE, case);
        }
    }
}

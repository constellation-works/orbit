//! Closing a task whose claim another machine holds. The dashboard's close
//! names what the owner recorded and the supported next step. It never tells
//! the operator to stop a run that already handed off, and it changes nothing.

use orbit_types::workflow::OwedCriterion;

use super::*;

crate::scenario_table!(
    close_refusal,
    settling_a_stopped_handoff_with_an_older_base_ci_report_answers_scope_missing,
    closing_a_merged_handoff_owing_a_criterion_names_the_hold_and_its_missing_proof,
    closing_a_merged_handoff_with_nothing_owed_names_the_settlement_that_completes_it,
    closing_a_merged_handoff_owing_a_measurement_names_it_and_a_route_that_records_it,
    closing_a_merged_handoff_offers_its_route_only_once_the_measurement_is_met,
    closing_a_handoff_merged_at_an_unproven_head_never_offers_to_accept_the_shortfall,
    closing_discards_a_merge_read_for_a_claim_or_handoff_that_changed,
    closing_under_each_claim_state_says_only_what_the_owner_recorded
);

/// The workspace base is the handoff's landing branch, as a follower's is.
pub(super) const LANDS_ON_BASE: &str =
    "[workflow]\nbase_branch = \"release-landing\"\ndistributed_completion = \"done\"\n";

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

/// A stopped handoff of pull request `number` whose second criterion is owed to
/// the base branch's CI.
fn stopped_owing_a_criterion(number: u64) -> (Fixture, Handoff) {
    let fx = Fixture::with_config(LANDS_ON_BASE);
    *fx.handoff_unmet_criteria.borrow_mut() = Some(
        serde_json::from_value(json!([{
            "criterion": 2,
            "status": "partial",
            "reason": "the Linux run of the named test was not observed",
            "owed_to": "base_ci",
            "base_ci": {"scope": "all"},
        }]))
        .unwrap(),
    );
    let handoff = fx.handed_off(number, Authority::Stopped);
    (fx, handoff)
}

/// Merge `handoff`'s exact candidate as pull request `number` outside Orbit. A
/// stopped handoff has a real candidate, so its merge is a real commit on the
/// landing branch of the owner's `origin`, which settlement fetches.
fn merge_outside(fx: &Fixture, handoff: &Handoff, authority: Authority, number: u64) {
    merge_outside_at(fx, handoff, authority, number, false);
}

/// [`merge_outside`], with a commit nobody accepted on top of the candidate
/// when `extra_commit` is set.
pub(super) fn merge_outside_at(
    fx: &Fixture,
    handoff: &Handoff,
    authority: Authority,
    number: u64,
    extra_commit: bool,
) {
    fx.merge(number, &handoff.task, "alice", LANDING);
    if !authority.stopped() {
        return;
    }
    let mut head = accepted_task_handoff(fx.runtime.stored(), &handoff.claim_id)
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
    if extra_commit {
        head = commit_tree(
            &remote,
            &tree_of(&remote, &head),
            &[&head],
            "an unaccepted commit",
        );
    }
    let merge = commit_tree(
        &remote,
        &tree_of(&remote, &head),
        &[LANDING],
        "external squash merge",
    );
    update_ref(&remote, &format!("refs/heads/{LANDING}"), &merge);
    update_ref(&remote, &format!("refs/pull/{number}/head"), &head);
    let mut forge = fx.forge.0.lock().unwrap();
    (forge.recent[0].head_sha, forge.recent[0].merge_commit) = (head, merge);
}

/// The base CI of a stopped handoff's merge is shown only once the merged head
/// is verified as the accepted work.
fn settling_a_stopped_handoff_with_an_older_base_ci_report_answers_scope_missing() {
    for (number, extra_commit) in [(4980, false), (4981, true)] {
        let case = format!("extra commit: {extra_commit}");
        let fx = Fixture::with_config(LANDS_ON_BASE);
        *fx.report_before_claim.borrow_mut() = Some(
            json!({"run_id": "jrun-earlier", "criteria": [{
                "criterion": 1, "status": "partial", "reason": "the Linux run",
                "owed_to": "base_ci",
            }]})
            .to_string(),
        );
        *fx.handoff_unmet_criteria.borrow_mut() = None;
        let handoff = fx.handed_off(number, Authority::Stopped);
        merge_outside_at(&fx, &handoff, Authority::Stopped, number, extra_commit);
        fx.forge.0.lock().unwrap().base_ci =
            vec![super::owed_evidence::base_ci_run("macOS", 52, "failure")];

        let error = fx.settle_err(&handoff.task, &case);
        let reads = fx.forge.0.lock().unwrap().base_ci_reads.len();
        if extra_commit {
            assert!(error.contains("unverified_merged_head"), "{case}: {error}");
            has_none(&error, &["scope_missing", "recover-claim"], &case);
            assert_eq!(reads, 0, "{case}");
        } else {
            let recover = format!(
                "orbit task recover-claim {} --phase handed_off --status done",
                handoff.claim_id
            );
            has_all(
                &error,
                &[
                    "scope_missing",
                    "macOS failure (run 52 attempt 1, push)",
                    &recover,
                ],
                &case,
            );
            assert_eq!(reads, 1, "{case}");
        }
        review_handed_off(&fx, &handoff, &case);
    }
}

fn closing_a_merged_handoff_owing_a_criterion_names_the_hold_and_its_missing_proof() {
    let (fx, handoff) = stopped_owing_a_criterion(4970);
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
        let fx = Fixture::with_config(LANDS_ON_BASE);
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

/// Record an operator's post-deploy result for criterion 1, as the refusal
/// says to: a task comment on the owner.
fn record_measurement(fx: &Fixture, task: &str, outcome: &str) -> Result<(), OrbitError> {
    task::update_task_as_human(
        &fx.runtime,
        task,
        task::TaskUpdateParams {
            comment: Some(format!(
                "post-deploy: {outcome} 1\nmeasured on the deployed build"
            )),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .map(|_| ())
}

fn closing_a_merged_handoff_owing_a_measurement_names_it_and_a_route_that_records_it() {
    // What closing after the measurement does to the unmet report: accepts a
    // named shortfall, accepts an unreadable report, or nothing further.
    let shortfall: &[&str] = &[
        "also accepts the shortfall named here",
        "`--status blocked` or `--status backlog`",
        "Still missing: criterion 2 (partial",
    ];
    let unreadable: &[&str] = &[
        "also accepts a report of unmet criteria that cannot be read (",
        "to diagnose it instead, recover the claim with `--status blocked`",
    ];
    let nothing: &[&str] = &["with the evidence below it. Then close the task."];
    for (number, authority, report, closing) in [
        (4980, Authority::Stopped, "partial", shortfall),
        (4981, Authority::Stopped, "none", nothing),
        (4982, Authority::Revoked, "none", nothing),
        (4986, Authority::Stopped, "unreadable", unreadable),
    ] {
        let case = format!("{authority:?}, unmet report {report}, measurement owed");
        let fx = Fixture::with_config(LANDS_ON_BASE);
        *fx.handoff_owed_criteria.borrow_mut() = vec![owed_measurement()];
        match report {
            "partial" => *fx.handoff_unmet_criteria.borrow_mut() = Some(partial_criterion()),
            "unreadable" => {
                *fx.report_before_claim.borrow_mut() = Some("not json".to_string());
                *fx.handoff_unmet_criteria.borrow_mut() = None;
            }
            _ => {}
        }
        let handoff = fx.handed_off(number, authority);
        let task = handoff.task.as_str();
        merge_outside(&fx, &handoff, authority, number);

        let message = refused(&fx, task, Done, &case);
        has_all(
            &message,
            &[
                &format!("#{number} merged into {LANDING} as "),
                "a post-deploy measurement is still needed for criterion 1",
                &format!(
                    "orbit task recover-claim {} --phase handed_off --status review",
                    handoff.claim_id
                ),
                "`post-deploy: met 1`",
            ],
            &case,
        );
        has_all(&message, closing, &case);
        if report != "none" {
            has_none(&message, &["Then close the task"], &case);
        }
        has_none(
            &message,
            &["--status done", "accept the shortfall", "settle-merged"],
            &case,
        );
        has_none(&message, &STOP_ADVICE, &case);
        // Why the message orders the recovery first.
        let early = record_measurement(&fx, task, "met").expect_err(&case);
        has_all(&early.to_string(), &["active execution claim"], &case);

        recover_claim_as_operator(
            &fx.runtime,
            &handoff.claim_id,
            "handed_off",
            Review,
            "operator",
            "measure the deployed build",
            ("operator-recover", "close-refusal-measure"),
        )
        .expect("the named recovery succeeds");
        record_measurement(&fx, task, "met").expect("the released task takes the record");
        close(&fx, task, Done, true).expect(&case);
        fx.assert_status(task, Done, &case);
    }
}

/// A replacement handoff that owes nothing keeps an earlier delivery's record,
/// so its claim can be open on a task whose measurement is already recorded.
fn closing_a_merged_handoff_offers_its_route_only_once_the_measurement_is_met() {
    for (number, shortfall, outcome) in [
        (4983, true, "failed"),
        (4984, true, "met"),
        (4985, false, "met"),
    ] {
        let case = format!("shortfall {shortfall}, measurement {outcome}");
        let fx = Fixture::with_config(LANDS_ON_BASE);
        *fx.measured_before_claim.borrow_mut() = Some((owed_measurement(), outcome));
        if shortfall {
            *fx.handoff_unmet_criteria.borrow_mut() = Some(partial_criterion());
        }
        let handoff = fx.handed_off(number, Authority::Stopped);
        let task = handoff.task.as_str();
        merge_outside(&fx, &handoff, Authority::Stopped, number);

        let message = refused(&fx, task, Done, &case);
        review_handed_off(&fx, &handoff, &case);
        if outcome == "failed" {
            has_all(&message, &["still needed for criterion 1"], &case);
            has_none(&message, &["--status done", "settle-merged"], &case);
        } else if shortfall {
            has_all(&message, &["--status done", "accept the shortfall"], &case);
            has_none(&message, &["post-deploy"], &case);
            recover_claim_as_operator(
                &fx.runtime,
                &handoff.claim_id,
                "handed_off",
                Done,
                "operator",
                "accepted after measurement",
                ("operator-recover", "close-refusal-measured"),
            )
            .expect("the named recovery succeeds");
            fx.assert_status(task, Done, &case);
        } else {
            has_all(
                &message,
                &[&format!("orbit task settle-merged {task}")],
                &case,
            );
            has_none(&message, &["post-deploy"], &case);
            assert_eq!(fx.settle_one(task).pr_number, number, "{case}");
            fx.assert_done(task, &case);
        }
    }
}

pub(super) fn owed_measurement() -> OwedCriterion {
    OwedCriterion {
        criterion: 1,
        host: "hm_owner".into(),
        command: "measure the deployed build".into(),
        target: "p95 <= 150 ms".into(),
        candidate_evidence: String::new(),
    }
}

fn closing_a_handoff_merged_at_an_unproven_head_never_offers_to_accept_the_shortfall() {
    let case = "merged with an unaccepted commit";
    let (fx, handoff) = stopped_owing_a_criterion(4978);
    let task = handoff.task.as_str();
    merge_outside_at(&fx, &handoff, Authority::Stopped, 4978, true);

    let message = refused(&fx, task, Done, case);
    has_all(
        &message,
        &[
            &format!("#4978 merged into {LANDING} as "),
            "not proven to deliver the accepted work",
            &format!("orbit task reconcile-review inspect {task}"),
            "Still missing: criterion 2",
        ],
        case,
    );
    has_none(&message, &["--status done", "accept the shortfall"], case);
    has_none(&message, &["settle-merged"], case);
    let error = fx.settle_err(task, "settlement refuses that head");
    has_all(&error, &["held for review"], case);
    review_handed_off(&fx, &handoff, case);
}

fn closing_discards_a_merge_read_for_a_claim_or_handoff_that_changed() {
    for (case, identity) in [
        ("another claim, same pull request", "claim"),
        ("another handoff, same pull request", "handoff"),
    ] {
        let (fx, handoff) = stopped_owing_a_criterion(4979);
        let task = handoff.task.as_str();
        merge_outside(&fx, &handoff, Authority::Stopped, 4979);
        let old = match identity {
            "claim" => handoff.claim_id.clone(),
            _ => handoff.handoff_id.clone(),
        };
        let new = format!("{}-again", &old[..old.len() - 6]);
        let db = fx.runtime.base().global_root().join("orbit.db");
        // Every record of the old identity becomes the new one's, so only the
        // identity differs: the pull request, phase and authority stay.
        fx.forge.0.lock().unwrap().during_merged_read = Some(Box::new(move || {
            rusqlite::Connection::open(db)
                .unwrap()
                .execute(
                    "UPDATE task_coordination_rows
                     SET row_id = replace(row_id, ?1, ?2),
                         payload_json = replace(payload_json, ?1, ?2)",
                    [&old, &new],
                )
                .unwrap();
        }));
        let before = task::get_task_history(fx.runtime.stored(), task).unwrap();
        let message = close(&fx, task, Done, true).expect_err(case).to_string();
        has_all(&message, &["its claim changed while it was read"], case);
        has_none(&message, &["merged into", "--status done"], case);
        assert_eq!(
            task::get_task_history(fx.runtime.stored(), task).unwrap(),
            before,
            "{case}: nothing is written"
        );
        fx.assert_status(task, Review, case);

        // The next attempt reads for the claim that stands now.
        let again = close(&fx, task, Done, true).expect_err(case).to_string();
        has_all(&again, &[&format!("#4979 merged into {LANDING} as ")], case);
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

//! An active execution claim fences ordinary task commits, while settled
//! phases keep the store's existing unscoped-write behavior.

use orbit_store::contract::TaskDocumentUpdateParams;

use super::*;

fn append_unscoped_history(owner: &Coordinated, task_id: &str) -> Result<(), OrbitError> {
    owner
        .backends
        .commit_boundary
        .commit_task_transition(&orbit_store::contract::TaskCoordinationCommitParams {
            task_id: task_id.into(),
            actor: "test".into(),
            append_history: vec![orbit_types::task::TaskHistoryEntry {
                actor: None,
                at: Utc::now(),
                by: "test".into(),
                event: "unscoped_claim_guard_probe".into(),
                note: Some("verify ordinary task commit boundary".into()),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision: None,
                surface: None,
                caller: None,
            }],
            ..Default::default()
        })
        .map(|_| ())
}

fn assert_unscoped_history_refused(owner: &Coordinated, task_id: &str, phase: ExecutionClaimPhase) {
    let error = append_unscoped_history(owner, task_id)
        .expect_err("protecting claims reject ordinary task history commits");
    assert!(
        error.claim_refusal() == Some(orbit_common::ClaimRefusalKind::ActiveClaim),
        "{phase:?} classifies as ActiveClaim: {error}"
    );
    assert!(
        error
            .to_string()
            .contains("active execution claim requires a claim-scoped mutation"),
        "{phase:?} keeps the claim-scoped mutation fence: {error}"
    );
}

fn assert_unscoped_history_allowed(owner: &Coordinated, task_id: &str, phase: ExecutionClaimPhase) {
    append_unscoped_history(owner, task_id)
        .unwrap_or_else(|error| panic!("{phase:?} keeps unscoped commit behavior: {error}"));
}

#[test]
fn unscoped_task_commits_follow_every_protecting_claim_phase() {
    if !allocation_admission_isolated(
        "unscoped_claim_writes::unscoped_task_commits_follow_every_protecting_claim_phase",
    ) {
        return;
    }

    let claimed_owner = Coordinated::fixture();
    let claimed_task = claimed_owner.create_task("claimed phase");
    let claimed = claimed_owner
        .pull(&owner_request("claimed-phase"))
        .claim
        .expect("claim admitted");
    assert_eq!(claimed.phase, ExecutionClaimPhase::Claimed);
    assert_unscoped_history_refused(
        &claimed_owner,
        &claimed_task.id,
        ExecutionClaimPhase::Claimed,
    );

    let running = Delivery::admit(done_ship());
    assert_eq!(
        running.owner.claims()[0].phase,
        ExecutionClaimPhase::Running
    );
    assert_unscoped_history_refused(
        &running.owner,
        &running.claim.task_id,
        ExecutionClaimPhase::Running,
    );

    let handed_off = Delivery::admit(done_ship());
    handed_off
        .accept(Some(OWNER_POLICY))
        .expect("handoff accepted");
    assert_eq!(
        handed_off.owner.claims()[0].phase,
        ExecutionClaimPhase::HandedOff
    );
    assert_unscoped_history_refused(
        &handed_off.owner,
        &handed_off.claim.task_id,
        ExecutionClaimPhase::HandedOff,
    );

    let repair = Delivery::admit(done_ship());
    repair.accept(Some(OWNER_POLICY)).expect("handoff accepted");
    let accepted = repair
        .owner
        .backends
        .task
        .coordination
        .accepted_handoff(&repair.claim.claim_id)
        .expect("accepted handoff");
    let operator = repair.operator();
    repair
        .owner
        .mutate(
            &operator,
            "dispatch-guard-probe",
            &ClaimMutation::DispatchLanding {
                handoff_id: accepted.handoff_id.clone(),
                job_run_id: None,
            },
        )
        .expect("landing attempt dispatched");
    repair
        .owner
        .mutate(
            &operator,
            "stop-guard-probe",
            &ClaimMutation::StopLanding {
                handoff_id: accepted.handoff_id,
                reason: "candidate needs a repair".into(),
                disposition: orbit_store::contract::LandingStopDisposition::Repair,
            },
        )
        .expect("repairable landing stop");
    assert_eq!(
        repair.owner.claims()[0].phase,
        ExecutionClaimPhase::RepairPending
    );
    assert_unscoped_history_refused(
        &repair.owner,
        &repair.claim.task_id,
        ExecutionClaimPhase::RepairPending,
    );
}

#[test]
fn settled_claim_phases_keep_unscoped_task_commits() {
    if !allocation_admission_isolated(
        "unscoped_claim_writes::settled_claim_phases_keep_unscoped_task_commits",
    ) {
        return;
    }

    let failed = Delivery::admit(done_ship());
    failed
        .owner
        .mutate(
            &failed.worker(),
            "fail-guard-probe",
            &ClaimMutation::Fail(ClaimEvidence {
                summary: Some("the candidate failed".into()),
                ..Default::default()
            }),
        )
        .expect("claim failed");
    assert_eq!(failed.owner.claims()[0].phase, ExecutionClaimPhase::Failed);
    assert_unscoped_history_allowed(
        &failed.owner,
        &failed.claim.task_id,
        ExecutionClaimPhase::Failed,
    );

    let revoked = Delivery::admit(done_ship());
    revoked
        .owner
        .mutate(
            &revoked.worker(),
            "release-guard-probe",
            &ClaimMutation::Release(ClaimEvidence {
                summary: Some("the executor returned the claim".into()),
                ..Default::default()
            }),
        )
        .expect("claim released");
    assert_eq!(
        revoked.owner.claims()[0].phase,
        ExecutionClaimPhase::Revoked
    );
    assert_unscoped_history_allowed(
        &revoked.owner,
        &revoked.claim.task_id,
        ExecutionClaimPhase::Revoked,
    );

    let landed = Delivery::admit(done_ship());
    landed.accept(Some(OWNER_POLICY)).expect("handoff accepted");
    let accepted = landed
        .owner
        .backends
        .task
        .coordination
        .accepted_handoff(&landed.claim.claim_id)
        .expect("accepted handoff");
    let operator = landed
        .operator()
        .with_handoff_observation(landed.observation(Some(OWNER_POLICY)));
    landed
        .owner
        .mutate(
            &operator,
            "dispatch-landed-guard-probe",
            &ClaimMutation::DispatchLanding {
                handoff_id: accepted.handoff_id.clone(),
                job_run_id: None,
            },
        )
        .expect("landing attempt dispatched");
    landed
        .owner
        .mutate(
            &operator,
            "complete-landed-guard-probe",
            &ClaimMutation::CompleteLanding {
                handoff_id: accepted.handoff_id,
                evidence: "verified merge".into(),
            },
        )
        .expect("handoff landed");
    assert_eq!(landed.owner.claims()[0].phase, ExecutionClaimPhase::Landed);
    assert_unscoped_history_allowed(
        &landed.owner,
        &landed.claim.task_id,
        ExecutionClaimPhase::Landed,
    );
}

fn update_unscoped_document(owner: &Coordinated, task_id: &str) -> Result<(), OrbitError> {
    owner
        .backends
        .task
        .document
        .update_task_document(
            task_id,
            TaskDocumentUpdateParams {
                actor: "test".into(),
                title: Some("unscoped update probe".into()),
                ..Default::default()
            },
        )
        .map(|_| ())
}

fn assert_unscoped_update_names_recovery(
    owner: &Coordinated,
    task_id: &str,
    phase: ExecutionClaimPhase,
    recovery: &str,
) {
    let error =
        update_unscoped_document(owner, task_id).expect_err("protecting claim refuses task update");
    assert_eq!(
        error.claim_refusal(),
        Some(orbit_common::ClaimRefusalKind::ActiveClaim),
        "{phase:?} classifies as ActiveClaim: {error}"
    );
    assert_eq!(
        error.wire_code(),
        "invalid_input",
        "{phase:?} keeps the invalid-input wire code: {error}"
    );
    let message = error.to_string();
    assert!(
        message.contains("active execution claim requires a claim-scoped mutation"),
        "{phase:?} keeps the claim-scoped mutation fence: {message}"
    );
    assert!(
        message.contains(&format!("(task {task_id}, run ")),
        "{phase:?} names the claiming run: {message}"
    );
    assert!(
        message.contains(recovery),
        "{phase:?} names its recovery: {message}"
    );
}

#[test]
fn unscoped_task_update_names_phase_recovery() {
    if !allocation_admission_isolated(
        "unscoped_claim_writes::unscoped_task_update_names_phase_recovery",
    ) {
        return;
    }

    let claimed_owner = Coordinated::fixture();
    let claimed_task = claimed_owner.create_task("claimed update phase");
    let claimed = claimed_owner
        .pull(&owner_request("claimed-update-phase"))
        .claim
        .expect("claim admitted");
    assert_eq!(claimed.phase, ExecutionClaimPhase::Claimed);
    assert_unscoped_update_names_recovery(
        &claimed_owner,
        &claimed_task.id,
        ExecutionClaimPhase::Claimed,
        "wait for it to settle",
    );

    let running = Delivery::admit(done_ship());
    assert_eq!(
        running.owner.claims()[0].phase,
        ExecutionClaimPhase::Running
    );
    assert_unscoped_update_names_recovery(
        &running.owner,
        &running.claim.task_id,
        ExecutionClaimPhase::Running,
        "wait for it to settle",
    );
    let artifact_error = running
        .owner
        .upsert_artifacts(
            &running.claim.task_id,
            vec![json_artifact("probe.json".into(), b"{}".to_vec())],
        )
        .expect_err("protecting claim refuses artifact write");
    assert!(
        artifact_error
            .to_string()
            .contains("recover the claim from the owner's operator console"),
        "Running artifact refusal names its recovery: {artifact_error}"
    );

    let handed_off = Delivery::admit(done_ship());
    handed_off
        .accept(Some(OWNER_POLICY))
        .expect("handoff accepted");
    assert_eq!(
        handed_off.owner.claims()[0].phase,
        ExecutionClaimPhase::HandedOff
    );
    assert_unscoped_update_names_recovery(
        &handed_off.owner,
        &handed_off.claim.task_id,
        ExecutionClaimPhase::HandedOff,
        "land it through that authority",
    );

    let repair = Delivery::admit(done_ship());
    repair.accept(Some(OWNER_POLICY)).expect("handoff accepted");
    let accepted = repair
        .owner
        .backends
        .task
        .coordination
        .accepted_handoff(&repair.claim.claim_id)
        .expect("accepted handoff");
    let operator = repair.operator();
    repair
        .owner
        .mutate(
            &operator,
            "dispatch-update-probe",
            &ClaimMutation::DispatchLanding {
                handoff_id: accepted.handoff_id.clone(),
                job_run_id: None,
            },
        )
        .expect("landing attempt dispatched");
    repair
        .owner
        .mutate(
            &operator,
            "stop-update-probe",
            &ClaimMutation::StopLanding {
                handoff_id: accepted.handoff_id,
                reason: "candidate needs a repair".into(),
                disposition: orbit_store::contract::LandingStopDisposition::Repair,
            },
        )
        .expect("repairable landing stop");
    assert_eq!(
        repair.owner.claims()[0].phase,
        ExecutionClaimPhase::RepairPending
    );
    assert_unscoped_update_names_recovery(
        &repair.owner,
        &repair.claim.task_id,
        ExecutionClaimPhase::RepairPending,
        "automatic repair is pending",
    );
}

/// [ORB-24233] A landing's completion hold on a handed-off claim is written
/// through the claim: the unscoped task write the landing used to make is still
/// fenced, and the claim-scoped hold is accepted and lands its history entry.
#[test]
fn landing_completion_hold_is_claim_scoped_while_handed_off() {
    if !allocation_admission_isolated(
        "unscoped_claim_writes::landing_completion_hold_is_claim_scoped_while_handed_off",
    ) {
        return;
    }

    let delivery = Delivery::admit(done_ship());
    delivery
        .accept(Some(OWNER_POLICY))
        .expect("handoff accepted");
    assert_eq!(
        delivery.owner.claims()[0].phase,
        ExecutionClaimPhase::HandedOff
    );
    let accepted = delivery
        .owner
        .backends
        .task
        .coordination
        .accepted_handoff(&delivery.claim.claim_id)
        .expect("accepted handoff");
    let operator = delivery.operator();
    delivery
        .owner
        .mutate(
            &operator,
            "dispatch-hold-probe",
            &ClaimMutation::DispatchLanding {
                handoff_id: accepted.handoff_id.clone(),
                job_run_id: None,
            },
        )
        .expect("landing attempt dispatched");

    // The landing's completion hold reaches the store through
    // `with_task_write_lock` (`apply_task_automation_update`), so probe that
    // entry point rather than the commit boundary.
    let refused_err = delivery
        .owner
        .task_store()
        .with_task_write_lock(&delivery.claim.task_id, &mut || Ok(()))
        .expect_err("a handed-off claim refuses the unscoped landing task write");
    assert_eq!(
        refused_err.claim_refusal(),
        Some(orbit_common::ClaimRefusalKind::ActiveClaim),
        "the handed-off landing write classifies as ActiveClaim: {refused_err}"
    );
    let refused = refused_err.to_string();
    assert!(
        refused.contains("active execution claim requires a claim-scoped mutation"),
        "the handed-off landing write keeps the claim-scoped mutation fence: {refused}"
    );
    assert!(
        refused.contains("its handoff awaits the owner's completion authority"),
        "the refusal names the handed-off completion authority: {refused}"
    );

    let hold = orbit_types::task::TaskHistoryEntry {
        actor: None,
        at: Utc::now(),
        by: "system".into(),
        event: orbit_types::workflow::COMPLETION_HELD_EVENT.into(),
        note: Some("completion hold probe".into()),
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: None,
        surface: None,
        caller: None,
    };
    delivery
        .owner
        .mutate(
            &operator,
            "completion-hold-probe",
            &ClaimMutation::RecordLandingCompletionHold {
                handoff_id: accepted.handoff_id.clone(),
                history: hold,
                comment: "held for a person to approve".into(),
            },
        )
        .expect("landing completion hold is accepted through the handed-off claim");

    assert_eq!(
        delivery.owner.claims()[0].phase,
        ExecutionClaimPhase::HandedOff,
        "a completion hold changes no claim authority"
    );
    let recorded = delivery
        .owner
        .backends
        .task
        .history
        .get_task_history(&delivery.claim.task_id)
        .expect("history read")
        .expect("task exists");
    assert!(
        recorded
            .iter()
            .any(|entry| entry.event == orbit_types::workflow::COMPLETION_HELD_EVENT),
        "the claim-scoped hold lands its completion_held history entry"
    );
}

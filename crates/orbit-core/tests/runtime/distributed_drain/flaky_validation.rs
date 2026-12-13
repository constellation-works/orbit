//! Accepted claimed evidence uses the same owner friction dedupe as local delivery.

use orbit_core::app::task;
use orbit_core::runtime::stored::friction::WorkspaceFrictions as FrictionStore;
use orbit_engine::ReviewGate;
use orbit_store::contract::FrictionListFilter;
use orbit_types::task::TaskDecision;
use orbit_types::workflow::{FLAKY_VALIDATION_EVENT, FlakyValidation};

use super::*;

#[test]
fn claimed_flaky_evidence_records_history_and_reuses_local_signature() {
    if !isolated(
        module_path!(),
        "claimed_flaky_evidence_records_history_and_reuses_local_signature",
    ) {
        return;
    }
    let pair = Pair::with_owner_config(
        "[workflow]\nrequired_validation_commands = [\"test\"]\n",
        &[None],
    );
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let mut delivered = handoff(&pair.admission(&leaf));
    let owner = &pair.wire.owner;
    let context = ClaimInvocation::trusted_worker(
        delivered.task_id.clone(),
        delivered.claim_id.clone(),
        delivered.machine_id.clone(),
        Some(ClaimRun {
            machine_id: delivered.machine_id.clone(),
            run_id: delivered.run_id.clone(),
        }),
    );
    let flaky = FlakyValidation {
        command: "test".into(),
        base_sha: delivered.candidate.base.commit.clone(),
        tested_head: delivered.candidate.candidate.commit.clone(),
        run_id: delivered.run_id.clone(),
        failures: ["test suite::flaky".into()].into(),
        selection: json!({"failing_tests": ["suite::flaky"]}),
        original_exit_code: 100,
        original_output: "test suite::flaky ... FAILED".into(),
        base_output: "1 passed".into(),
        rerun_output: "1 passed".into(),
        rerun_tests_run: 1,
        validation_env: json!({}),
    };
    let log = HandoffValidationLog {
        schema_version: 1,
        workspace_id: delivered.workspace_id.clone(),
        task_id: delivered.task_id.clone(),
        claim_id: delivered.claim_id.clone(),
        machine_id: delivered.machine_id.clone(),
        run_id: delivered.run_id.clone(),
        candidate: delivered.candidate.clone(),
        tested_head: delivered.candidate.candidate.commit.clone(),
        command: flaky.command.clone(),
        exit_code: 0,
        output: flaky.rerun_output.clone(),
        known_red: None,
        flaky: Some(flaky.clone()),
    };
    let artifact = TaskArtifact {
        path: "validation/flaky.json".into(),
        content: serde_json::to_vec(&log).unwrap(),
        media_type: "application/json".into(),
        created_by: None,
    };
    delivered.validation = vec![HandoffArtifactRef {
        path: artifact.path.clone(),
        sha256: sha256_hex(&artifact.content),
    }];
    task::mutate_execution_claim(
        owner.host(),
        Some(&context),
        "flaky-log",
        &ClaimMutation::Evidence(ClaimEvidence {
            artifacts: vec![artifact],
            ..Default::default()
        }),
    )
    .unwrap();
    let observation = HandoffObservation {
        candidate: delivered.candidate.clone(),
        footprint_widening: vec![],
        required_commands: vec!["test".into()],
        owner_completion_authority: None,
        review: None,
        known_red: vec![],
        light_delivery: Vec::new(),
    };
    let accept = || {
        orbit_core::app::review::accept_task_handoff(
            owner,
            &context,
            "accept-flaky",
            delivered.clone(),
            observation.clone(),
        )
        .unwrap();
    };
    let store = FrictionStore::open(
        owner.stored().sqlite_store().unwrap(),
        owner.base().workspace_id().unwrap(),
        orbit_core::runtime::data_root(owner.base()).join("frictions"),
    )
    .unwrap();
    let frictions = || store.list(&FrictionListFilter::default()).unwrap();
    assert!(
        frictions().is_empty(),
        "nothing is recorded before acceptance"
    );
    // Acceptance alone records the accepted claim's flaky friction against
    // the delivered task, so a dropped record fails here.
    accept();
    let recorded = frictions();
    assert_eq!(recorded.len(), 1, "acceptance records one friction");
    let accepted = &recorded[0];
    assert_eq!(
        accepted.record.during_task.as_deref(),
        Some(delivered.task_id.as_str())
    );
    // The local validator then records the same signature for its own task,
    // and a retried acceptance after a lost reply records it again: both
    // reuse the accepted friction.
    let local_task = backlog_task(owner, &pair.owner_repo, "src/local.rs", None);
    ReviewGate::record_flaky_validation(
        &orbit_core::test_support::EngineHost::new(owner),
        &local_task,
        &flaky,
    )
    .unwrap();
    accept();
    assert_eq!(
        frictions().len(),
        1,
        "accepted claim, local validation and acceptance retry share one flaky signature"
    );
    let history = task::get_task_history(owner.stored(), &delivered.task_id).unwrap();
    assert!(
        history
            .iter()
            .any(|entry| entry.event == FLAKY_VALIDATION_EVENT
                && entry.decision == Some(TaskDecision::FlakyValidation(flaky.clone()))
                && entry.note == Some(flaky.text()))
    );
}

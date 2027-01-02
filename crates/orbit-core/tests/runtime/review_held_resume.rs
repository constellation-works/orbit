//! [ORB-14450] A candidate held on named external evidence is resumed after
//! the evidence arrives, and the evidence follows it across an unchanged
//! patch, through the runtime's stores and the real review gate.

use chrono::Utc;
use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_engine::Dispatch;
use orbit_engine::RunLifecycle;
use orbit_engine::execute_deterministic_action;
use orbit_types::task::{TaskDecision, TaskStatus};
use orbit_types::workflow::{
    HeldReviewEvidenceDecision, HeldReviewEvidenceOutcome, JobRunState,
    REVIEW_EVIDENCE_HOLD_ARTIFACT, REVIEW_GATE_ARTIFACT, ReviewCertificate, ReviewEvidenceHold,
    ReviewVerdict,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;

use super::review_continuation::{
    attach, attach_as_operator, interrupted_report, manifest, run_review_pipeline,
};
use super::review_gate_audit::Fixture;

fn git(repo: &Path, args: &[&str]) -> String {
    let mut command = crate::git_test_support::command();
    let output = command.args(args).current_dir(repo).output().unwrap();
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn artifact<T: serde::de::DeserializeOwned>(fixture: &Fixture, path: &str) -> T {
    serde_json::from_slice(
        &task::get_task_artifact(fixture.runtime.stored(), &fixture.task_id, path)
            .unwrap()
            .unwrap()
            .content,
    )
    .unwrap()
}

#[test]
fn evidence_arriving_after_a_checkpoint_resume_requeues_the_original_owners_task() {
    if !super::dispatch_admission::isolated(
        "review_held_resume::evidence_arriving_after_a_checkpoint_resume_requeues_the_original_owners_task",
    ) {
        return;
    }
    let mut fixture = Fixture::new();
    let owner = fixture.input["job_run_id"].as_str().unwrap().to_string();
    let record = orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .get_job_run(&owner)
        .unwrap()
        .unwrap();
    orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .mark_job_run_running(&owner, Utc::now(), std::process::id())
        .unwrap();
    orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .finalize_job_run(&owner, JobRunState::Interrupted, Utc::now(), None)
        .unwrap();
    // Resume admission restores in-progress without changing the reused
    // worktree's checkpoint-owner binding.
    task::update_task_with_identity(
        &fixture.runtime,
        &fixture.task_id,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
        Some("codex".into()),
        None,
    )
    .unwrap();
    let resumed = orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .insert_job_run(
            &record.job_id,
            2,
            Utc::now(),
            record.input.clone(),
            Some(owner.clone()),
        )
        .unwrap()
        .run_id;
    fixture.input["run_id"] = json!(resumed);
    fixture.admit();
    let mut report = interrupted_report(&fixture);
    report["external_evidence"] = json!([{
        "kind": "native_os", "name": "Native check", "command": "native check",
        "artifact": "evidence/native.json",
    }]);
    report["validation"].as_array_mut().unwrap().push(json!({
        "id": "V2", "command": "native check", "outcome": "not_run", "role": "required",
    }));
    fixture.put_report(&report);
    assert!(
        fixture.settle().is_err(),
        "unavailable evidence holds delivery"
    );
    let hold: ReviewEvidenceHold = artifact(&fixture, REVIEW_EVIDENCE_HOLD_ARTIFACT);
    assert_eq!(hold.run_id, resumed, "the hold names the settling run");
    let task = task::get_task(fixture.runtime.stored(), &fixture.task_id).unwrap();
    assert_eq!(task.status, TaskStatus::InProgress);
    assert_eq!(task.job_run_id.as_deref(), Some(owner.as_str()));

    // A later unrelated delivery cannot be requeued by this hold, even if
    // it uses the same job and the original evidence subsequently arrives.
    let unrelated = orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .insert_job_run(&record.job_id, 1, Utc::now(), record.input, None)
        .unwrap()
        .run_id;
    let bind = |run: &str| {
        task::update_task_with_identity(
            &fixture.runtime,
            &fixture.task_id,
            TaskUpdateParams {
                job_run_id: Some(Some(run.into())),
                ..Default::default()
            },
            Some("codex".into()),
            None,
        )
        .unwrap();
    };
    bind(&unrelated);
    attach_as_operator(
        &fixture,
        "evidence/native.json",
        &json!({
            "schema_version": 1, "attempt_id": hold.attempt_id, "candidate": hold.candidate,
            "kind": "native_os", "name": "Native check", "command": "native check",
            "outcome": "passed", "log_artifact": "evidence/native-log.json",
        }),
    );
    let log = json!({"output": "passed"});
    attach_as_operator(&fixture, "evidence/native-log.json", &log);
    assert_eq!(
        task::get_task(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .status,
        TaskStatus::InProgress,
        "a hold cannot release an unrelated delivery"
    );

    bind(&owner);
    attach_as_operator(&fixture, "evidence/native-log.json", &log);
    let task = task::get_task(fixture.runtime.stored(), &fixture.task_id).unwrap();
    assert_eq!(
        task.status,
        TaskStatus::Backlog,
        "ORB-16407: evidence from a resumed review must requeue its checkpoint owner's task"
    );
    assert_eq!(task.job_run_id.as_deref(), Some(owner.as_str()));
    let history = task::get_task_history(fixture.runtime.stored(), &fixture.task_id).unwrap();
    let receipt = history.last().unwrap();
    assert_eq!(receipt.event, "review_evidence_received");
    assert_eq!(
        receipt.decision,
        Some(TaskDecision::HeldReviewEvidence(
            HeldReviewEvidenceDecision {
                outcome: HeldReviewEvidenceOutcome::Received,
                held_run_id: hold.run_id.clone(),
            }
        )),
        "the receipt names the held run, not the checkpoint owner"
    );
    let expected_note = format!(
        "run={}; all named external checks arrived for the held candidate; \
         queued for fresh review.",
        hold.run_id
    );
    assert_eq!(receipt.note.as_deref(), Some(expected_note.as_str()));
    attach_as_operator(&fixture, "evidence/native-log.json", &log);
    assert_eq!(
        task::get_task_history(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .iter()
            .filter(|entry| entry.event == "review_evidence_received")
            .count(),
        1,
        "repeated evidence does not requeue the task again"
    );
}

/// Hold the fixture's candidate on one native check, then attach a passing
/// result and its log so the receipt requeues the task. Returns the hold and
/// the reviewer's report, to repeat under the next attempt.
fn hold_and_receive(fixture: &mut Fixture) -> (ReviewEvidenceHold, Value) {
    fixture.admit();
    let mut report = interrupted_report(fixture);
    report["external_evidence"] = json!([{
        "kind": "native_os", "name": "macOS run", "command": "native macos",
        "artifact": "evidence/macos.json",
    }]);
    report["validation"].as_array_mut().unwrap().push(json!({
        "id": "V2", "command": "native macos", "outcome": "not_run", "role": "required",
    }));
    fixture.put_report(&report);
    run_review_pipeline(fixture);
    let hold: ReviewEvidenceHold = artifact(fixture, REVIEW_EVIDENCE_HOLD_ARTIFACT);
    attach_as_operator(
        fixture,
        "evidence/macos.json",
        &json!({
            "schema_version": 1, "attempt_id": hold.attempt_id, "candidate": hold.candidate,
            "kind": "native_os", "name": "macOS run", "command": "native macos",
            "outcome": "passed", "log_artifact": "evidence/macos-log.json",
        }),
    );
    attach_as_operator(
        fixture,
        "evidence/macos-log.json",
        &json!({"output": "passed"}),
    );
    assert_eq!(
        task::get_task(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .status,
        TaskStatus::Backlog,
        "the receipt requeues the held task"
    );
    (hold, report)
}

/// The task's next delivery run, admitted and linked as worktree setup does.
fn next_run(fixture: &mut Fixture, hold: &ReviewEvidenceHold) -> String {
    let previous = orbit_core::app::run::show_job_run(&fixture.runtime, &hold.run_id).unwrap();
    let next = orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), previous.input, None)
        .unwrap();
    orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .apply_task_automation_update(
            &fixture.task_id,
            orbit_engine::TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                job_run_id: Some(next.run_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();
    fixture.input["job_run_id"] = json!(next.run_id);
    next.run_id
}

/// Check out `main` as the next run's clean base, resume the task's
/// candidate onto it, and commit what it applied as the commit step does.
fn resume_onto_main(fixture: &Fixture, hold: &ReviewEvidenceHold) -> Value {
    git(&fixture.repo, &["checkout", "--quiet", "--detach", "main"]);
    let base_sha = git(&fixture.repo, &["rev-parse", "HEAD"]);
    let resumed = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&fixture.runtime),
        "candidate_resume",
        &json!({}),
        &json!({
            "job_run_id": fixture.input["job_run_id"],
            "task_ids": [fixture.task_id],
            "workspace_path": fixture.input["workspace_path"],
            "base_sha": base_sha,
            "prior_job_run_id": hold.run_id,
        }),
        false,
        &HashMap::new(),
        None,
    )
    .unwrap();
    assert_eq!(resumed["outcome"], "resumed_held", "{resumed}");
    assert_eq!(resumed["implement"], false, "no implementation step runs");
    assert_eq!(resumed["source_sha"], hold.candidate.commit.as_str());
    git(&fixture.repo, &["add", "-A"]);
    git(
        &fixture.repo,
        &["commit", "--quiet", "-m", "resumed candidate"],
    );
    resumed
}

fn tree(fixture: &Fixture, revision: &str) -> String {
    git(
        &fixture.repo,
        &["rev-parse", &format!("{revision}^{{tree}}")],
    )
}

fn commit_on_main(fixture: &Fixture, file: &str) -> String {
    let head = git(&fixture.repo, &["rev-parse", "HEAD"]);
    git(&fixture.repo, &["checkout", "--quiet", "main"]);
    std::fs::write(fixture.repo.join(file), "base moved\n").unwrap();
    git(&fixture.repo, &["add", file]);
    git(
        &fixture.repo,
        &["commit", "--quiet", "-m", "the base moves"],
    );
    let main = git(&fixture.repo, &["rev-parse", "HEAD"]);
    git(&fixture.repo, &["checkout", "--quiet", "--detach", &head]);
    main
}

/// Review the admitted candidate with `report` repeating the held check, as
/// a fresh reviewer that cannot run it does.
fn review(fixture: &Fixture, report: &mut Value) {
    report["attempt_id"] = fixture.input["admission"]["attempt_id"].clone();
    fixture.put_report(report);
    run_review_pipeline(fixture);
}

fn an_evidence_receipt_resumes_the_held_candidate_and_its_review_finds_the_evidence() {
    let mut fixture = Fixture::new_with_required_commands(&["native macos"]);
    let (hold, mut report) = hold_and_receive(&mut fixture);
    // A task pilot widens the selectors while the task waits in backlog.
    task::update_task_with_identity(
        &fixture.runtime,
        &fixture.task_id,
        TaskUpdateParams {
            context_files: Some(vec!["file:candidate.txt".into(), "file:.gitignore".into()]),
            ..Default::default()
        },
        Some("codex".into()),
        None,
    )
    .unwrap();
    let next = next_run(&mut fixture, &hold);
    resume_onto_main(&fixture, &hold);
    assert_ne!(
        git(&fixture.repo, &["rev-parse", "HEAD"]),
        hold.candidate.commit
    );
    assert_eq!(
        tree(&fixture, "HEAD"),
        hold.candidate.tree,
        "on the hold's own base the resumed candidate is the held tree"
    );

    fixture.admit();
    let admission = &fixture.input["admission"];
    assert_eq!(admission["evidence_carry"], Value::Null, "{admission}");
    assert!(
        admission["task_selectors"][&fixture.task_id]
            .as_array()
            .unwrap()
            .contains(&json!("file:.gitignore")),
        "the resumed review reads the current selectors: {admission}"
    );
    let input = manifest(&fixture);
    assert_eq!(input.satisfied_external_evidence.len(), 1);
    assert_eq!(input.evidence_carried, None);

    review(&fixture, &mut report);
    assert_eq!(
        orbit_core::app::run::show_job_run(&fixture.runtime, &next)
            .unwrap()
            .state,
        JobRunState::Success
    );
    assert_eq!(
        orbit_core::app::run::read_run_state(fixture.runtime.stored(), &next)
            .unwrap()
            .unwrap()
            .pipeline["review_gate_settle"]["gate"],
        "passed"
    );
    let still: ReviewEvidenceHold = artifact(&fixture, REVIEW_EVIDENCE_HOLD_ARTIFACT);
    assert_eq!(still.run_id, hold.run_id, "no second hold");
    let certificate: ReviewCertificate = artifact(&fixture, REVIEW_GATE_ARTIFACT);
    assert_eq!(certificate.verdict, ReviewVerdict::Accept);
    assert_eq!(certificate.final_candidate.tree, hold.candidate.tree);
    assert_eq!(certificate.evidence_carried, None);
}

fn evidence_carries_across_a_rebase_only_while_the_patch_is_unchanged() {
    let mut fixture = Fixture::new_with_required_commands(&["native macos"]);
    let (hold, mut report) = hold_and_receive(&mut fixture);
    commit_on_main(&fixture, "base.txt");
    let next = next_run(&mut fixture, &hold);
    resume_onto_main(&fixture, &hold);
    let resumed_tree = tree(&fixture, "HEAD");
    assert_ne!(resumed_tree, hold.candidate.tree);

    fixture.admit();
    let carry = fixture.input["admission"]["evidence_carry"].clone();
    assert_eq!(carry["outcome"], "carried", "{carry}");
    assert_eq!(carry["carried"]["from_tree"], hold.candidate.tree.as_str());
    assert_eq!(carry["carried"]["to_tree"], resumed_tree.as_str());
    assert!(!carry["carried"]["patch_id"].as_str().unwrap().is_empty());
    let input = manifest(&fixture);
    assert_eq!(
        serde_json::to_value(&input.evidence_carried).unwrap(),
        carry["carried"]
    );
    assert_eq!(input.satisfied_external_evidence.len(), 1);

    review(&fixture, &mut report);
    assert_eq!(
        orbit_core::app::run::show_job_run(&fixture.runtime, &next)
            .unwrap()
            .state,
        JobRunState::Success
    );
    let certificate: ReviewCertificate = artifact(&fixture, REVIEW_GATE_ARTIFACT);
    assert_eq!(certificate.verdict, ReviewVerdict::Accept);
    assert_eq!(certificate.final_candidate.tree, resumed_tree);
    assert_eq!(
        serde_json::to_value(&certificate.evidence_carried).unwrap(),
        carry["carried"],
        "the report records the carry"
    );

    // Completion rebases the reviewed head cleanly onto a newer base and asks
    // for a re-review: the same rule carries the evidence again.
    let reviewed = git(&fixture.repo, &["rev-parse", "HEAD"]);
    let newer = commit_on_main(&fixture, "later.txt");
    git(&fixture.repo, &["rebase", "--quiet", "main"]);
    let rebased = git(&fixture.repo, &["rev-parse", "HEAD"]);
    assert_ne!(rebased, reviewed);
    let mut state = orbit_core::app::run::read_run_state(fixture.runtime.stored(), &next)
        .unwrap()
        .unwrap();
    state.pipeline["complete_pr"] = json!({
        "re_review_required": true,
        "rebased": {"head_sha": rebased, "base_sha": newer},
    });
    orbit_core::app::run::write_run_state(fixture.runtime.stored(), &next, &state).unwrap();
    let mut rereview = fixture.input.clone();
    rereview["re_review_after"] = json!("complete_pr");
    rereview["completion"] = json!("done");
    let admitted = orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .run_deterministic(
            "review_gate_admit",
            &json!({}),
            &rereview,
            Default::default(),
        )
        .unwrap();
    assert_eq!(
        admitted["evidence_carry"]["outcome"], "carried",
        "{admitted}"
    );
    assert_eq!(
        admitted["evidence_carry"]["carried"]["from_tree"],
        hold.candidate.tree.as_str(),
        "the evidence is still the result checked on the held tree"
    );
    assert_eq!(
        admitted["evidence_carry"]["carried"]["to_tree"],
        tree(&fixture, "HEAD").as_str()
    );
    assert_eq!(manifest(&fixture).satisfied_external_evidence.len(), 1);

    // A completion rebase whose conflict resolution changed the patch does
    // not carry it.
    std::fs::write(fixture.repo.join("candidate.txt"), "after, resolved\n").unwrap();
    git(
        &fixture.repo,
        &["commit", "--quiet", "-am", "resolve conflict"],
    );
    let resolved = git(&fixture.repo, &["rev-parse", "HEAD"]);
    state.pipeline["complete_pr"]["rebased"]["head_sha"] = json!(resolved);
    orbit_core::app::run::write_run_state(fixture.runtime.stored(), &next, &state).unwrap();
    let admitted = orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .run_deterministic(
            "review_gate_admit",
            &json!({}),
            &rereview,
            Default::default(),
        )
        .unwrap();
    assert_eq!(
        admitted["evidence_carry"],
        json!({
            "outcome": "rerequested", "reason": "patch_changed",
            "from_tree": hold.candidate.tree, "to_tree": tree(&fixture, "HEAD"),
        })
    );
    assert!(manifest(&fixture).satisfied_external_evidence.is_empty());
}

fn evidence_an_agent_rewrote_does_not_carry_across_a_rebase() {
    let mut fixture = Fixture::new_with_required_commands(&["native macos"]);
    let (hold, _) = hold_and_receive(&mut fixture);
    commit_on_main(&fixture, "base.txt");
    next_run(&mut fixture, &hold);
    resume_onto_main(&fixture, &hold);
    // [ORB-14530] The implementer re-puts the held tree's result unchanged:
    // the bytes are the operator's, but the latest writer is an agent.
    let result: Value = artifact(&fixture, "evidence/macos.json");
    attach(&fixture, "evidence/macos.json", &result);

    fixture.admit();
    assert_eq!(
        fixture.input["admission"]["evidence_carry"],
        Value::Null,
        "an agent-written result on the held tree must not carry"
    );
    assert!(manifest(&fixture).satisfied_external_evidence.is_empty());
}

fn a_resumed_candidate_whose_patch_changed_is_held_again_for_its_own_evidence() {
    let mut fixture = Fixture::new_with_required_commands(&["native macos"]);
    let (hold, mut report) = hold_and_receive(&mut fixture);
    let next = next_run(&mut fixture, &hold);
    resume_onto_main(&fixture, &hold);
    std::fs::write(fixture.repo.join("candidate.txt"), "after, and more\n").unwrap();
    git(
        &fixture.repo,
        &["commit", "--quiet", "-am", "implementer change"],
    );
    let changed_tree = tree(&fixture, "HEAD");

    fixture.admit();
    assert_eq!(
        fixture.input["admission"]["evidence_carry"],
        json!({
            "outcome": "rerequested", "reason": "patch_changed",
            "from_tree": hold.candidate.tree, "to_tree": changed_tree,
        })
    );
    assert!(manifest(&fixture).satisfied_external_evidence.is_empty());

    review(&fixture, &mut report);
    assert_eq!(
        orbit_core::app::run::show_job_run(&fixture.runtime, &next)
            .unwrap()
            .state,
        JobRunState::Held
    );
    let again: ReviewEvidenceHold = artifact(&fixture, REVIEW_EVIDENCE_HOLD_ARTIFACT);
    assert_eq!(again.run_id, next);
    assert_eq!(again.candidate.tree, changed_tree);
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    an_evidence_receipt_resumes_the_held_candidate_and_its_review_finds_the_evidence_scenarios,
    an_evidence_receipt_resumes_the_held_candidate_and_its_review_finds_the_evidence,
    evidence_carries_across_a_rebase_only_while_the_patch_is_unchanged,
    evidence_an_agent_rewrote_does_not_carry_across_a_rebase,
    a_resumed_candidate_whose_patch_changed_is_held_again_for_its_own_evidence
);

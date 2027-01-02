//! Subsequent authorized `source_repair` recovery after `blocked_adoption_conflict`.
//!
//! When a repair run adopts a conflicting candidate (`candidate_resume` with
//! `repair.trigger = conflict`), fails before implementation executes, and its
//! terminal `pr_failure_handoff` returns `blocked_adoption_conflict` (keeping
//! the open PR head untouched, preserving the conflict worktree and saving
//! `adoption-conflict-<run>.patch`), a subsequent authorized `source_repair`
//! recovers the existing PR whether targeting the failed repair run or the
//! original publisher, while refusing whenever implementation or publication
//! actually ran or the conflict worktree was mutated.

use orbit_core::app::task;
use orbit_types::workflow::activity_job::{V2AuditEnvelope, V2AuditEvent, V2AuditEventKind};
use orbit_types::workflow::{
    FinalRecoveryCheckpoint, FinalRecoveryCheckpointOutcome, FinalRecoveryDecision,
    FinalRecoveryKey, FinalRecoveryRepairCommit, JobRun, JobRunState, PipelineState,
};
use std::path::Path;

use super::failed_publication::escalate;
use super::published_owner::{checkpoint, save_run};
use super::*;

const WORKTREE_INDEX: u32 = 0;

const ADOPTION_INDEX: u32 = 1;

const IMPLEMENT_INDEX: u32 = 2;

const COMMIT_INDEX: u32 = 3;

const VALIDATE_INDEX: u32 = 6;

const PUSH_INDEX: u32 = 7;

pub(super) struct ConflictIncident {
    pub(super) fixture: Fixture,
    pub(super) repair_run_id: String,
    conflict_worktree: PathBuf,
    conflict_base_sha: String,
    implement_activity_event_id: String,
}

fn emit_audit(
    f: &Fixture,
    run_id: &str,
    event_id: &str,
    parent_event_id: Option<&str>,
    kind: V2AuditEventKind,
) {
    let event = V2AuditEvent {
        envelope: V2AuditEnvelope {
            schema_version: 1,
            event_type: kind.event_type().into(),
            event_id: event_id.into(),
            ts: Utc::now(),
            run_id: run_id.into(),
            agent_identity: "system".into(),
            parent_event_id: parent_event_id.map(str::to_string),
            workspace_path: None,
        },
        kind,
    };
    f.runtime
        .stored()
        .insert_v2_audit_event(&orbit_core::test_support::V2AuditEventInsertParams {
            workspace_id: f.runtime.base().workspace_id().unwrap(),
            event_id: event.envelope.event_id.clone(),
            source: "v2_envelope".into(),
            schema_version: 1,
            event_type: event.envelope.event_type.clone(),
            ts: event.envelope.ts,
            run_id: run_id.into(),
            agent_identity: "system".into(),
            parent_event_id: event.envelope.parent_event_id.clone(),
            workspace_path: None,
            payload_json: serde_json::to_string(&event).unwrap(),
        })
        .unwrap();
}

/// Configure the fixture job with the production step order
/// (`worktree -> resume_candidate -> implement_bundle(implement_one) -> commit -> ...`)
/// and `failure_activity: pr_failure_handoff`, updating `f.source`'s recorded
/// step indices to match.
fn install_realistic_pipeline(f: &mut Fixture) {
    let activities = f._root.path().join("global/resources/activities");
    for name in ["agent_implement", "final_recovery"] {
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("assets/activities/{name}.yaml")),
            activities.join(format!("{name}.yaml")),
        )
        .unwrap();
    }
    let yaml = r#"schemaVersion: 2
kind: Job
metadata:
  name: task_pr_pipeline
spec:
  state: enabled
  task_delivery: {}
  failure_activity: pr_failure_handoff
  final_recovery_activity: final_recovery
  steps:
    - {id: worktree, target: 'activity:worktree_setup'}
    - {id: resume_candidate, target: 'activity:candidate_resume'}
    - id: implement_bundle
      loop:
        items: '{{ input.task_ids }}'
        max_iterations: 1
        steps:
          - {id: implement_one, target: 'activity:agent_implement'}
    - {id: commit, target: 'activity:git_commit'}
    - {id: prepare_branch, target: 'activity:pr_prepare'}
    - {id: sync_base, target: 'activity:git_rebase'}
    - {id: validate, target: 'activity:candidate_validate'}
    - {id: push, target: 'activity:git_push'}
    - {id: pr_open, target: 'activity:pr_open'}
    - {id: complete_pr, target: 'activity:pr_complete'}
"#;
    std::fs::write(
        f._root
            .path()
            .join("global/resources/jobs/task_pr_pipeline.yaml"),
        yaml,
    )
    .unwrap();

    f.state.step_states.clear();
    f.state.step_outputs.clear();
    f.state.step_output_pointers.clear();
    for (index, id) in [
        (0u32, "worktree"),
        (3u32, "commit"),
        (4u32, "prepare_branch"),
        (5u32, "sync_base"),
        (7u32, "push"),
        (8u32, "pr_open"),
    ] {
        if let Some(output) = f.state.pipeline.get(id).cloned() {
            f.state
                .record_step(index, JobRunState::Success, Some(output), None);
        }
    }
    f.state.compact_for_terminal(JobRunState::Cancelled);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &f.state).unwrap();
}

/// Build the full real-Git `blocked_adoption_conflict` incident:
/// `R0` published PR #17 -> `R1` admitted via `source_repair` -> `origin/main`
/// advances with a conflicting edit -> `R1` runs `worktree_setup` +
/// `candidate_resume` (conflict) -> `implement_bundle` fails before agent
/// launch -> `final_recovery` escalates -> `pr_failure_handoff` returns
/// `blocked_adoption_conflict`, leaving PR #17 untouched and preserving `W1` +
/// `adoption-conflict-<R1>.patch`.
fn build_blocked_adoption_conflict_incident(settle_final_recovery: bool) -> ConflictIncident {
    conflict_incident(settle_final_recovery, false)
}

fn conflict_incident(settle_final_recovery: bool, with_repair: bool) -> ConflictIncident {
    conflict_incident_after(settle_final_recovery, with_repair, |_| {})
}

/// [`conflict_incident`] with `prepare` applied to the published task before
/// the first repair is admitted.
pub(super) fn conflict_incident_after(
    settle_final_recovery: bool,
    with_repair: bool,
    prepare: impl FnOnce(&mut Fixture),
) -> ConflictIncident {
    let mut f = Fixture::with_policy("before-landing");
    install_realistic_pipeline(&mut f);
    prepare(&mut f);
    if with_repair {
        std::fs::write(f.repo.join("fix.txt"), "completion fix").unwrap();
        git(&f.repo, &["add", "fix.txt"]);
        git(&f.repo, &["commit", "-qm", "local completion repair"]);
        let tip = git(&f.repo, &["rev-parse", "HEAD"]);
        let complete = json!({"phase":"complete","re_review_required":true,
            "rebased":{"head":f.branch,"base":"main","base_sha":f.base,
            "head_sha":tip,"head_sha_before":f.head,"remote_sha_before":f.head,"rewritten":false}});
        checkpoint(&f, &f.source.run_id, 9, "complete_pr", complete);
        assert_eq!(f.inspect()["candidate_head_sha"], tip);
    }

    let first_submit = f.submit(f.inspect());
    let first = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        first_submit,
    )
    .unwrap();
    let repair_run_id = first["run_id"].as_str().unwrap().to_string();
    f.wait(&repair_run_id);

    // Advance `origin/main` with a conflicting edit to `source.txt`.
    git(&f.repo, &["checkout", "-q", "main"]);
    std::fs::write(f.repo.join("source.txt"), "conflicting base advance\n").unwrap();
    git(&f.repo, &["add", "source.txt"]);
    git(&f.repo, &["commit", "-qm", "conflicting base advance"]);
    git(&f.repo, &["push", "-q", "origin", "main"]);
    let conflict_base_sha = git(&f.repo, &["rev-parse", "HEAD"]);
    git(&f.repo, &["checkout", "-q", &f.branch]);

    f.start_actions(&repair_run_id);
    let setup = f.action(
        "worktree_setup",
        json!({
            "job_run_id": repair_run_id,
            "run_id": repair_run_id,
            "task_ids": [f.task],
            "base": "main",
            "base_sync": "remote",
        }),
    );
    assert_eq!(setup["base_sha"], conflict_base_sha);
    let conflict_worktree = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    checkpoint(
        &f,
        &repair_run_id,
        WORKTREE_INDEX,
        "worktree",
        setup.clone(),
    );

    let resumed = f.action(
        "candidate_resume",
        json!({
            "job_run_id": repair_run_id,
            "task_ids": [f.task],
            "workspace_path": conflict_worktree,
            "base_sha": setup["base_sha"],
        }),
    );
    assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
    assert_eq!(resumed["implement"], true, "{resumed}");
    assert_eq!(resumed["repair"]["trigger"], "conflict", "{resumed}");
    assert_eq!(
        resumed["repair"]["conflicting_paths"],
        json!(["source.txt"]),
        "{resumed}"
    );
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["reused_head_sha"], f.head);
    assert_eq!(resumed["prior_pull_request"], "17");
    checkpoint(
        &f,
        &repair_run_id,
        ADOPTION_INDEX,
        "resume_candidate",
        resumed,
    );

    // Record the realistic preflight-failure audit trail: `implement_bundle`
    // and `implement_one` started, `agent_implement` preflight failed with
    // "no credential source" before any CLI process launched.
    emit_audit(
        &f,
        &repair_run_id,
        &format!("{repair_run_id}-worktree"),
        None,
        V2AuditEventKind::StepStarted {
            step_id: "worktree".into(),
        },
    );
    emit_audit(
        &f,
        &repair_run_id,
        &format!("{repair_run_id}-resume"),
        None,
        V2AuditEventKind::StepStarted {
            step_id: "resume_candidate".into(),
        },
    );
    let bundle_evt = format!("{repair_run_id}-impl-bundle");
    let one_evt = format!("{repair_run_id}-impl-one");
    let act_evt = format!("{repair_run_id}-impl-act");
    emit_audit(
        &f,
        &repair_run_id,
        &bundle_evt,
        None,
        V2AuditEventKind::StepStarted {
            step_id: "implement_bundle".into(),
        },
    );
    emit_audit(
        &f,
        &repair_run_id,
        &one_evt,
        Some(&bundle_evt),
        V2AuditEventKind::StepStarted {
            step_id: "implement_one".into(),
        },
    );
    emit_audit(
        &f,
        &repair_run_id,
        &act_evt,
        Some(&one_evt),
        V2AuditEventKind::ActivityStarted {
            activity_name: "implement_one".into(),
            activity_type: "agent_loop".into(),
        },
    );

    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &repair_run_id)
        .unwrap()
        .unwrap();
    state.record_step(
        IMPLEMENT_INDEX,
        JobRunState::Failed,
        None,
        Some(json!("no credential source")),
    );
    orbit_core::app::run::write_run_state(f.runtime.stored(), &repair_run_id, &state).unwrap();

    if settle_final_recovery {
        escalate(&f, &repair_run_id);
    }

    let run =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &repair_run_id).unwrap();
    let handoff = f.action(
        "pr_failure_handoff",
        json!({
            "run_id": repair_run_id,
            "failed_step_id": "implement_bundle",
            "activity_name": "agent_implement",
            "error_code": "pipeline_step_failed",
            "error_message": "no credential source",
            "job_input": run.input,
            "pipeline": state.pipeline,
        }),
    );
    assert_eq!(
        handoff["decision"], "blocked_adoption_conflict",
        "{handoff}"
    );
    assert_eq!(handoff["published"], false);
    assert_eq!(handoff["pr_created"], false);
    assert_eq!(handoff["pull_request"], "17");
    assert_eq!(handoff["branch"], f.branch);
    assert_eq!(handoff["head_sha"], conflict_base_sha);
    assert_eq!(handoff["conflicting_paths"], json!(["source.txt"]));

    let artifact_name = format!("adoption-conflict-{repair_run_id}.patch");
    let patch_artifact = task::get_task_artifact(f.runtime.stored(), &f.task, &artifact_name)
        .unwrap()
        .expect("adoption-conflict patch artifact must be saved");
    let patch_text = String::from_utf8(patch_artifact.content).unwrap();
    assert!(patch_text.contains("<<<<<<< HEAD"), "{patch_text}");

    state.record_failure_activity(
        "pr_failure_handoff".into(),
        "implement_bundle".into(),
        handoff,
    );
    orbit_core::app::run::write_run_state(f.runtime.stored(), &repair_run_id, &state).unwrap();

    let mut run =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &repair_run_id).unwrap();
    run.state = JobRunState::Failed;
    run.pid = None;
    run.finished_at = Some(Utc::now());
    save_run(&f, &run);

    // Open PR head and remote branch must still be at `f.head` untouched.
    assert_eq!(
        git(
            &f.repo,
            &["ls-remote", "origin", &format!("refs/heads/{}", f.branch)]
        )
        .split_whitespace()
        .next(),
        Some(f.head.as_str()),
        "blocked_adoption_conflict must leave origin PR head untouched"
    );
    let task_record = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task_record.status, TaskStatus::Blocked);
    assert_eq!(
        task_record.job_run_id.as_deref(),
        Some(repair_run_id.as_str())
    );
    assert_eq!(task_record.github_pr_number(), Some("17"));

    ConflictIncident {
        fixture: f,
        repair_run_id,
        conflict_worktree,
        conflict_base_sha,
        implement_activity_event_id: act_evt,
    }
}

/// Drive a newly admitted recovery run all the way through adoption, conflict
/// resolution, commit, rebase, validation, push, and PR reuse, verifying PR #17
/// is preserved and the original conflict worktree stays untouched.
fn complete_recovery_run(
    f: &Fixture,
    recovery_run_id: &str,
    conflict_worktree: &Path,
    conflict_base_sha: &str,
) {
    let conflict_bytes_before =
        std::fs::read_to_string(conflict_worktree.join("source.txt")).unwrap();
    assert!(conflict_bytes_before.contains("<<<<<<< HEAD"));

    f.start_actions(recovery_run_id);
    let setup = f.action(
        "worktree_setup",
        json!({
            "job_run_id": recovery_run_id,
            "run_id": recovery_run_id,
            "task_ids": [f.task],
            "base": "main",
            "base_sync": "remote",
        }),
    );
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    let resumed = f.action(
        "candidate_resume",
        json!({
            "job_run_id": recovery_run_id,
            "task_ids": [f.task],
            "workspace_path": checkout,
            "base_sha": setup["base_sha"],
        }),
    );
    assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
    assert_eq!(resumed["implement"], true, "{resumed}");
    assert_eq!(resumed["repair"]["trigger"], "conflict", "{resumed}");
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["reused_head_sha"], f.head);
    assert_eq!(resumed["prior_pull_request"], "17");
    assert_eq!(git(&checkout, &["branch", "--show-current"]), f.branch);

    // Resolve the conflict cleanly in the new worktree.
    std::fs::write(
        checkout.join("source.txt"),
        "resolved candidate over advanced base\n",
    )
    .unwrap();
    f.action(
        "git_commit",
        json!({
            "job_run_id": recovery_run_id,
            "scope": "all",
            "workspace_path": checkout,
            "base_sha": setup["base_sha"],
            "base_ref": setup["base_ref"],
        }),
    );
    let pr_input = json!({
        "job_run_id": recovery_run_id,
        "completed_task_ids": [f.task],
        "workspace_path": checkout,
        "head": f.branch,
        "branch": f.branch,
        "base": "main",
        "base_ref": setup["base_ref"],
        "base_sha": setup["base_sha"],
    });
    let prepared = f.action("pr_prepare", pr_input.clone());
    let mut rebase_input = pr_input.clone();
    for (key, value) in prepared.as_object().unwrap() {
        rebase_input[key] = value.clone();
    }
    f.action("git_rebase", rebase_input);
    let validated = f.action("candidate_validate", pr_input.clone());
    assert_eq!(validated["decision"], "passed");

    let pushed = f.action("git_push", pr_input.clone());
    assert_eq!(pushed["force_with_lease"], true);
    checkpoint(f, recovery_run_id, PUSH_INDEX, "push", pushed);
    let repaired_head = git(&checkout, &["rev-parse", "HEAD"]);
    assert_ne!(repaired_head, f.head);

    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(repaired_head);
    std::fs::write(&f.answer, answer.to_string()).unwrap();

    let opened = f.action("pr_open", pr_input);
    assert_eq!(opened["pr_number"], "17");
    assert_eq!(opened["pr_reused"], true);
    assert_eq!(
        git(&f.repo, &["show", &format!("{repaired_head}:source.txt")]),
        "resolved candidate over advanced base"
    );

    // The preserved conflict worktree stayed intact throughout recovery.
    assert_eq!(
        git(conflict_worktree, &["rev-parse", "HEAD"]),
        conflict_base_sha
    );
    assert_eq!(
        std::fs::read_to_string(conflict_worktree.join("source.txt")).unwrap(),
        conflict_bytes_before
    );
}

fn inspect_for(f: &Fixture, run_id: &str) -> Result<Value, String> {
    let mut req = f.request("inspect");
    req["id"] = json!(run_id);
    orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        req,
    )
    .map_err(|error| error.to_string())
}

fn assert_both_refused(f: &Fixture, repair_run_id: &str, case: &str, expected_fragment: &str) {
    let before_reservations = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == "source_repair_reserved")
        .count();
    for (label, target) in [
        ("original publisher", f.source.run_id.as_str()),
        ("blocked_adoption_conflict run", repair_run_id),
    ] {
        let error = inspect_for(f, target).unwrap_err();
        assert!(
            error.contains("source repair refused"),
            "{case} ({label}): unexpected error: {error}"
        );
        if !expected_fragment.is_empty() {
            assert!(
                error.contains(expected_fragment),
                "{case} ({label}): expected `{expected_fragment}` in `{error}`"
            );
        }
    }
    let after_reservations = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == "source_repair_reserved")
        .count();
    assert_eq!(
        after_reservations, before_reservations,
        "{case}: refused inspection must reserve nothing"
    );
}

fn original_inspection_keeps_the_conflicting_completion_repair() {
    let incident = conflict_incident(true, true);
    let f = &incident.fixture;
    let kept = inspect_for(f, &incident.repair_run_id).unwrap();
    let tip = &kept["binding"]["candidate_head_sha"];
    assert!(tip.is_string() && tip != &f.head, "{kept}");
    let original = inspect_for(f, &f.source.run_id).unwrap();
    assert_eq!(
        &original["binding"]["candidate_head_sha"], tip,
        "{original}"
    );
}

fn blocked_adoption_conflict_recovers_by_targeting_failed_repair_run() {
    let ConflictIncident {
        fixture: f,
        repair_run_id,
        conflict_worktree,
        conflict_base_sha,
        ..
    } = build_blocked_adoption_conflict_incident(true);

    let inspection = inspect_for(&f, &repair_run_id).unwrap();
    let binding = inspection["binding"].clone();
    assert_eq!(binding["source_run_id"], repair_run_id);
    assert_eq!(binding["branch"], f.branch);
    assert_eq!(binding["head_sha"], f.head);
    assert_eq!(binding["pull_request"], "17");
    assert!(inspection["policy_digest"].is_null());

    let mut submit = f.submit(binding);
    submit["id"] = json!(repair_run_id);
    submit["source_repair"]["request_key"] = json!("repair-2");
    submit["source_repair"]["diagnosis"] = json!(
        "Previous repair hit blocked_adoption_conflict before implementation; resolve the merge conflict on the existing PR."
    );
    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        submit.clone(),
    )
    .unwrap();
    assert_eq!(admitted["replayed"], false);
    assert_eq!(admitted["retry_source_run_id"], repair_run_id);
    assert_eq!(admitted["completion"], "review");
    let recovery_id = admitted["run_id"].as_str().unwrap().to_string();
    f.wait(&recovery_id);

    // Idempotent replay of the new request_key returns the same run.
    let replayed = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        submit,
    )
    .unwrap();
    assert_eq!(replayed["run_id"], recovery_id);
    assert_eq!(replayed["replayed"], true);

    complete_recovery_run(&f, &recovery_id, &conflict_worktree, &conflict_base_sha);
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .iter()
            .filter(|entry| entry.event == "source_repair_reserved")
            .count(),
        2
    );
}

fn blocked_adoption_conflict_recovers_by_targeting_original_publisher() {
    let ConflictIncident {
        fixture: f,
        repair_run_id,
        conflict_worktree,
        conflict_base_sha,
        ..
    } = build_blocked_adoption_conflict_incident(true);

    // A read-only final_recovery invocation parented strictly under
    // `final_recovery` (with no repair commit) does not block admission.
    let fr_act = format!("{repair_run_id}-fr-act");
    emit_audit(
        &f,
        &repair_run_id,
        &fr_act,
        None,
        V2AuditEventKind::ActivityStarted {
            activity_name: "final_recovery".into(),
            activity_type: "agent_loop".into(),
        },
    );
    emit_audit(
        &f,
        &repair_run_id,
        &format!("{repair_run_id}-fr-cli"),
        Some(&fr_act),
        V2AuditEventKind::CliInvocationStarted {
            provider: "codex".into(),
            reasoning_effort: None,
            configuration_fingerprint: None,
            task_scope_blob_ref: None,
            argv_redacted: vec!["codex".into()],
            stdin_blob_ref: None,
            model: Some("fixture-model".into()),
            cwd: Some(conflict_worktree.to_string_lossy().into_owned()),
            wall_clock_timeout_ms: 60_000,
            print_timeout_ms: None,
            effective_deadline_ms: None,
            sandbox_backend: Some("none".into()),
            sandbox_trusted_wrapper: None,
            sandbox_probe_outcome: Some("skipped".into()),
            sandbox_write_enforcement: None,
            sandbox_read_enforcement: None,
        },
    );

    let inspection = inspect_for(&f, &f.source.run_id).unwrap();
    let binding = inspection["binding"].clone();
    assert_eq!(binding["source_run_id"], f.source.run_id);
    assert_eq!(binding["superseded"]["run_id"], repair_run_id);
    assert_eq!(binding["branch"], f.branch);
    assert_eq!(binding["head_sha"], f.head);
    assert_eq!(binding["pull_request"], "17");

    let mut submit = f.submit(binding);
    submit["source_repair"]["request_key"] = json!("repair-2");
    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        submit,
    )
    .unwrap();
    assert_eq!(admitted["replayed"], false);
    assert_eq!(admitted["retry_source_run_id"], f.source.run_id);
    let recovery_id = admitted["run_id"].as_str().unwrap().to_string();
    f.wait(&recovery_id);

    complete_recovery_run(&f, &recovery_id, &conflict_worktree, &conflict_base_sha);
}

fn blocked_adoption_conflict_refuses_when_implementation_or_publication_ran() {
    // Case 1: Unsettled final recovery refuses both routes.
    {
        let incident = build_blocked_adoption_conflict_incident(false);
        let f = &incident.fixture;
        let orig_err = inspect_for(f, &f.source.run_id).unwrap_err();
        assert!(
            orig_err.contains("no settled final recovery"),
            "unsettled original route: {orig_err}"
        );
        let handoff_err = inspect_for(f, &incident.repair_run_id).unwrap_err();
        assert!(
            handoff_err.contains("final-recovery-settled failed state"),
            "unsettled handoff route: {handoff_err}"
        );
    }

    // Mutable checkpoint / worktree / PR / artifact negative cases on one
    // settled incident, restoring each mutation cleanly before the next.
    let incident = build_blocked_adoption_conflict_incident(true);
    let f = &incident.fixture;
    let id = &incident.repair_run_id;
    let worktree = &incident.conflict_worktree;

    // Baseline succeeds on both routes.
    inspect_for(f, &f.source.run_id).unwrap();
    inspect_for(f, id).unwrap();

    let original_run: JobRun =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), id).unwrap();
    let original_state: PipelineState =
        orbit_core::app::run::read_run_state(f.runtime.stored(), id)
            .unwrap()
            .unwrap();

    // Case 2: Implementation succeeded and failed later at protected `validate` step.
    {
        let mut state = original_state.clone();
        state.record_step(IMPLEMENT_INDEX, JobRunState::Success, None, None);
        state.record_step(VALIDATE_INDEX, JobRunState::Failed, None, None);
        if let Some(cp) = state.failure_activity_checkpoint.as_mut() {
            cp.failed_step_id = "validate".into();
            cp.output["failed_step_id"] = json!("validate");
        }
        orbit_core::app::run::write_run_state(f.runtime.stored(), id, &state).unwrap();
        assert_both_refused(
            f,
            id,
            "reached validate after implementation",
            "candidate/publication",
        );
        orbit_core::app::run::write_run_state(f.runtime.stored(), id, &original_state).unwrap();
    }

    // Case 2b: Implementation step succeeded without reaching a protected action.
    {
        let mut state = original_state.clone();
        state.record_step(IMPLEMENT_INDEX, JobRunState::Success, None, None);
        if let Some(cp) = state.failure_activity_checkpoint.as_mut() {
            cp.failed_step_id = "implement_bundle".into();
            cp.output["failed_step_id"] = json!("implement_bundle");
        }
        orbit_core::app::run::write_run_state(f.runtime.stored(), id, &state).unwrap();
        assert_both_refused(
            f,
            id,
            "implementation succeeded without protected action",
            "progressed past adoption",
        );
        orbit_core::app::run::write_run_state(f.runtime.stored(), id, &original_state).unwrap();
    }

    // Case 3: Publication checkpoint (`commit` or `push`) recorded.
    for (label, key, index) in [
        ("commit checkpoint", "commit", COMMIT_INDEX),
        ("push checkpoint", "push", PUSH_INDEX),
    ] {
        let mut state = original_state.clone();
        state.record_step(
            index,
            JobRunState::Success,
            Some(json!({"phase": key})),
            None,
        );
        state.record_pipeline_output(key, json!({"phase": key}));
        orbit_core::app::run::write_run_state(f.runtime.stored(), id, &state).unwrap();
        assert_both_refused(f, id, label, "candidate/publication");
        orbit_core::app::run::write_run_state(f.runtime.stored(), id, &original_state).unwrap();
    }

    // Case 4: `final_recovery` applied `resume` or recorded a `repair_commit`.
    {
        let mut state = original_state.clone();
        state.final_recovery = Some(FinalRecoveryCheckpoint {
            key: FinalRecoveryKey {
                run_id: id.clone(),
                attempt: 1,
            },
            failed_step_id: "implement_bundle".into(),
            task_id: f.task.clone(),
            observed: None,
            base_ref: Some("origin/main".into()),
            admitted_at: Utc::now(),
            decision: Some(FinalRecoveryDecision::Resume {
                step_id: "implement_bundle".into(),
                rationale: "retry".into(),
            }),
            fault: Default::default(),
            repair_commit: Some(FinalRecoveryRepairCommit {
                workspace_path: worktree.clone(),
                head_sha_before: incident.conflict_base_sha.clone(),
                head_sha: f.head.clone(),
            }),
            resume_context: None,
            outcome: Some(FinalRecoveryCheckpointOutcome::Resume),
        });
        orbit_core::app::run::write_run_state(f.runtime.stored(), id, &state).unwrap();
        assert_both_refused(f, id, "final_recovery resumed or mutated", "final recovery");
        orbit_core::app::run::write_run_state(f.runtime.stored(), id, &original_state).unwrap();
    }

    // Case 5: Extra uncommitted file written in the conflict worktree.
    {
        let stray = worktree.join("extra-agent-edit.txt");
        std::fs::write(&stray, "agent wrote another file\n").unwrap();
        assert_both_refused(f, id, "extra file in conflict worktree", "uncommitted work");
        std::fs::remove_file(&stray).unwrap();
    }

    // Case 6: Conflicting file edited after handoff (both partial edit keeping
    // markers and manual resolution removing markers).
    {
        let conflict_file = worktree.join("source.txt");
        let saved = std::fs::read(&conflict_file).unwrap();
        let mut partial = b"partial agent edit\n".to_vec();
        partial.extend_from_slice(&saved);
        std::fs::write(&conflict_file, partial).unwrap();
        assert_both_refused(
            f,
            id,
            "partial edit to conflicting file after handoff",
            "changed after blocked_adoption_conflict handoff",
        );

        std::fs::write(&conflict_file, "manually resolved\n").unwrap();
        assert_both_refused(
            f,
            id,
            "manually resolved conflict file",
            "unresolved adoption conflict",
        );
        std::fs::write(&conflict_file, saved).unwrap();
    }

    // Case 7: Commit made in the conflict worktree (HEAD moved past base_sha).
    {
        let saved = std::fs::read(worktree.join("source.txt")).unwrap();
        std::fs::write(worktree.join("source.txt"), "committed edit\n").unwrap();
        git(worktree, &["add", "source.txt"]);
        git(worktree, &["commit", "-qm", "unexpected worktree commit"]);
        assert_both_refused(f, id, "worktree HEAD moved", "HEAD moved");
        git(
            worktree,
            &["reset", "-q", "--hard", &incident.conflict_base_sha],
        );
        std::fs::write(worktree.join("source.txt"), saved).unwrap();
    }

    // Case 8: Remote PR head moved.
    {
        let original_pr = std::fs::read(&f.answer).unwrap();
        let mut moved: Value = serde_json::from_slice(&original_pr).unwrap();
        moved["headRefOid"] = json!(incident.conflict_base_sha);
        std::fs::write(&f.answer, moved.to_string()).unwrap();
        assert_both_refused(f, id, "PR head drifted", "provider PR identity changed");
        std::fs::write(&f.answer, original_pr).unwrap();
    }

    // Case 8b: Tampered `adoption-conflict-<run>.patch` artifact while the
    // conflict worktree exists refuses both routes.
    {
        let artifact_name = format!("adoption-conflict-{id}.patch");
        let saved = task::get_task_artifact(f.runtime.stored(), &f.task, &artifact_name)
            .unwrap()
            .unwrap();
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    upsert_artifacts: vec![orbit_types::task::TaskArtifact::from_bytes(
                        &artifact_name,
                        b"tampered patch bytes\n".to_vec(),
                    )],
                    ..Default::default()
                },
            )
            .unwrap();
        assert_both_refused(
            f,
            id,
            "tampered adoption-conflict patch artifact",
            "changed after blocked_adoption_conflict handoff",
        );
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    upsert_artifacts: vec![orbit_types::task::TaskArtifact::from_bytes(
                        &artifact_name,
                        saved.content,
                    )],
                    ..Default::default()
                },
            )
            .unwrap();
    }

    // Restore clean baseline and confirm both still pass before permanent audit
    // rows are appended.
    save_run(f, &original_run);
    inspect_for(f, &f.source.run_id).unwrap();
    inspect_for(f, id).unwrap();

    // Case 9: Permanent audit row proving implementation CLI actually started
    // under `implement_one` -> refuses both routes.
    emit_audit(
        f,
        id,
        &format!("{id}-impl-cli-started"),
        Some(&incident.implement_activity_event_id),
        V2AuditEventKind::CliInvocationStarted {
            provider: "codex".into(),
            reasoning_effort: None,
            configuration_fingerprint: None,
            task_scope_blob_ref: None,
            argv_redacted: vec!["codex".into()],
            stdin_blob_ref: None,
            model: Some("fixture-model".into()),
            cwd: Some(worktree.to_string_lossy().into_owned()),
            wall_clock_timeout_ms: 60_000,
            print_timeout_ms: None,
            effective_deadline_ms: None,
            sandbox_backend: Some("none".into()),
            sandbox_trusted_wrapper: None,
            sandbox_probe_outcome: Some("skipped".into()),
            sandbox_write_enforcement: None,
            sandbox_read_enforcement: None,
        },
    );
    assert_both_refused(
        f,
        id,
        "implementation CLI invocation started",
        "started implementation beyond candidate adoption",
    );
    drop(incident);

    // Case 10: Step recovery attempted on a fresh incident -> refuses both routes.
    {
        let incident2 = build_blocked_adoption_conflict_incident(true);
        let f2 = &incident2.fixture;
        let id2 = &incident2.repair_run_id;
        emit_audit(
            f2,
            id2,
            &format!("{id2}-step-recovery"),
            None,
            V2AuditEventKind::StepRecoveryAttempted {
                step_id: "implement_bundle".into(),
                recovery_activity: "step_failure_recovery".into(),
                recovery_succeeded: false,
                failure_phase: Some("execution".into()),
                error_message: Some("step failed".into()),
                output: None,
                decision: None,
            },
        );
        assert_both_refused(
            f2,
            id2,
            "step_failure_recovery attempted",
            "step recovery beyond candidate adoption",
        );
    }

    // Case 11: Protected `commit` step started in audit on a fresh incident ->
    // refuses both routes.
    {
        let incident3 = build_blocked_adoption_conflict_incident(true);
        let f3 = &incident3.fixture;
        let id3 = &incident3.repair_run_id;
        emit_audit(
            f3,
            id3,
            &format!("{id3}-commit-started"),
            None,
            V2AuditEventKind::StepStarted {
                step_id: "commit".into(),
            },
        );
        assert_both_refused(
            f3,
            id3,
            "commit step started in audit",
            "may have written a candidate before checkpointing",
        );
    }
}

crate::scenario_table!(
    blocked_adoption_conflict_recovery_scenarios,
    original_inspection_keeps_the_conflicting_completion_repair,
    blocked_adoption_conflict_recovers_by_targeting_failed_repair_run,
    blocked_adoption_conflict_recovers_by_targeting_original_publisher,
    blocked_adoption_conflict_refuses_when_implementation_or_publication_ran,
);

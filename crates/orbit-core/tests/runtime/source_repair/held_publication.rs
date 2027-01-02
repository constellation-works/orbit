#[path = "held_publication/approval_preview.rs"]
mod approval_preview;
#[path = "held_publication/held_successor_triage.rs"]
mod held_successor_triage;
#[path = "held_publication/republished_retry.rs"]
mod republished_retry;
#[path = "held_publication/review_conflict.rs"]
mod review_conflict;
#[path = "held_publication/validation_repair.rs"]
mod validation_repair;

use orbit_core::app::resident;
use orbit_core::app::task;
use orbit_engine::RunLifecycle;
use orbit_store::contract::JobRunStepParams;
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use orbit_types::workflow::{
    DeliveryRefusal, JobRun, JobTargetType, PipelineState, source_repair_reservations,
};

use super::*;
use crate::external_merge_fixture;

const REQUEUE_ROUTE: &str = "`orbit.task.recover` action `requeue`";

fn held_completion_fixture() -> Fixture {
    held_completion_fixture_with(DeliveryRefusal::CheckEvidenceInconclusive)
}

fn held_completion_fixture_with(code: DeliveryRefusal) -> Fixture {
    held_completion_fixture_with_policy(code, "none")
}

fn held_completion_fixture_with_policy(code: DeliveryRefusal, timing: &str) -> Fixture {
    let mut fixture = Fixture::with_policy(timing);
    hold_completion(&mut fixture, code);
    fixture
}

pub(super) fn hold_completion(fixture: &mut Fixture, code: DeliveryRefusal) {
    fixture.source.state = JobRunState::Held;
    fixture
        .runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run().put(
                &fixture.runtime.base().workspace_id().unwrap(),
                &fixture.source,
                None,
            )
        })
        .unwrap();
    // Completion failed after publication. The worker leaves the last
    // successful checkpoints intact and appends a run-level diagnostic.
    orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .complete_job_run_step(
            &fixture.source.run_id,
            &JobRunStepParams {
                step_index: 6,
                target_type: JobTargetType::Job,
                target_id: fixture.source.job_id.clone(),
                state: JobRunState::Held,
                started_at: fixture.source.created_at,
                finished_at: fixture.source.finished_at.unwrap(),
                duration_ms: None,
                exit_code: None,
                lock_wait_ms: None,
                agent_response_json: None,
                error_code: Some(code.error_code().into()),
                error_message: Some(format!("auto_fix_stopped: {}", code.error_code())),
            },
        )
        .unwrap();
}

fn published_completion_hold_starts_repair_at_published_head() {
    let f = held_completion_fixture();
    let binding = f.inspect();
    assert_eq!(binding["head_sha"], f.head);
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(f.inspect(), binding);
    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.submit(binding),
    )
    .unwrap();
    let id = admitted["run_id"].as_str().unwrap();
    assert_eq!(admitted["retry_source_run_id"], f.source.run_id);
    assert_eq!(admitted["completion"], "review");
    f.wait(id);
    f.start_actions(id);
    let setup = f.action(
        "worktree_setup",
        json!({"job_run_id":id,"task_ids":[f.task],"base":"main","base_sync":"remote"}),
    );
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    let resumed = f.action(
        "candidate_resume",
        json!({"job_run_id":id,"task_ids":[f.task],"workspace_path":checkout,
            "base_sha":setup["base_sha"],"prior_job_run_id":f.source.run_id}),
    );
    assert_eq!(resumed["implement"], true);
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["source_sha"], f.head);
    assert_eq!(resumed["reused_head_sha"], f.head);
    assert_eq!(resumed["prior_pull_request"], "17");
    assert_eq!(git(&checkout, &["branch", "--show-current"]), f.branch);
    // Source repair reapplies the published changes as uncommitted edits on
    // the current base. In this fixture the base is unchanged.
    git(&checkout, &["diff", "--exit-code", &f.head, "--"]);
    f.assert_original();
}

fn unpublished_held_run_cannot_authorize_repair() {
    let f = held_completion_fixture();
    git(&f.repo, &["push", "origin", "--delete", &f.branch]);
    let mut state = f.state.clone();
    let outputs = state.pipeline.as_object_mut().unwrap();
    outputs.remove("push");
    outputs.remove("pr_open");
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    f.replace_refs(Vec::new());
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.request("inspect"),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("source lacks push evidence"),
        "{error}"
    );
    assert_eq!(task::get_task(f.runtime.stored(), &f.task).unwrap(), task);
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
        history
    );
}

/// A blocked task whose held run never pushed has no published candidate for
/// `resume_delivery` to resume. The refusal names the requeue route for an
/// operator and for a resident cycle, and writes nothing.
fn blocked_unpushed_run_refusal_names_the_requeue_route() {
    let f = held_completion_fixture();
    git(&f.repo, &["push", "origin", "--delete", &f.branch]);
    let mut state = f.state.clone();
    let outputs = state.pipeline.as_object_mut().unwrap();
    outputs.remove("push");
    outputs.remove("pr_open");
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    block_fixture_task(&f);
    let refused = operator_resume_delivery_refusal(&f);
    assert!(!refused.contains(REQUEUE_ROUTE), "{refused}");
    assert!(refused.contains("Inspect the publishing run"), "{refused}");
    f.replace_refs(Vec::new());
    block_fixture_task(&f);
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.task.resume_delivery",
        json!({
            "id": f.task, "run_id": f.source.run_id,
            "diagnosis": "Publish the unpushed change",
        }),
    )
    .unwrap_err();
    let message = error.to_string();
    assert!(message.contains("source lacks push evidence"), "{message}");
    assert!(
        message.contains("`orbit.task.recover` action `requeue`"),
        "{message}"
    );
    assert_eq!(task::get_task(f.runtime.stored(), &f.task).unwrap(), task);
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
        history
    );

    let (_, broker) = resident_recovery_cycle(&f);
    let refused = resident_resume_delivery(&f, &broker).unwrap_err();
    assert!(
        format!("{refused:?}").contains("`orbit.task.recover` action `requeue`"),
        "{refused:?}"
    );
}

/// Leave the held fixture run without push or pull request evidence, as a
/// run that stopped before publishing.
fn strip_publication_evidence(f: &Fixture) -> PipelineState {
    git(&f.repo, &["push", "origin", "--delete", &f.branch]);
    let mut state = f.state.clone();
    let outputs = state.pipeline.as_object_mut().unwrap();
    outputs.remove("push");
    outputs.remove("pr_open");
    f.replace_refs(Vec::new());
    state
}

fn operator_resume_delivery_refusal(f: &Fixture) -> String {
    orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.task.resume_delivery",
        json!({
            "id": f.task, "run_id": f.source.run_id,
            "diagnosis": "Publish the unpushed change",
        }),
    )
    .unwrap_err()
    .to_string()
}

/// A blocked task whose `Failed` run (without settled final recovery, e.g.
/// after a transient `upgrade_pending`) published a `[BLOCKED]` pull request
/// through `pr_failure_handoff` with an authentic binding receipt.
fn unsettled_handoff_fixture() -> Fixture {
    let mut f = Fixture::handoff(false);
    std::fs::write(
        f._root.path().join("bin/gh"),
        format!(
            concat!(
                "#!/bin/sh\n",
                "case \"$1 $2\" in\n",
                " 'pr list') printf '['; cat '{}'; printf ']';;\n",
                " 'pr create') echo https://github.com/owner/repository/pull/17;;\n",
                " 'pr view') cat '{}';;\n",
                " *) exit 99;;\n",
                "esac\n",
            ),
            f.answer.display(),
            f.answer.display()
        ),
    )
    .unwrap();

    let definition_path = f
        ._root
        .path()
        .join("global/resources/jobs/task_pr_pipeline.yaml");
    let mut job: Value =
        serde_yaml::from_str(&std::fs::read_to_string(&definition_path).unwrap()).unwrap();
    job["spec"]["failure_activity"] = json!("pr_failure_handoff");
    job["spec"]["steps"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"validate","target":"activity:candidate_validate"}));
    std::fs::write(&definition_path, serde_yaml::to_string(&job).unwrap()).unwrap();

    let mut run = orbit_core::test_support::EngineHost::new(&f.runtime)
        .insert_job_run(
            "task_pr_pipeline",
            1,
            Utc::now(),
            Some(json!({
                "task_ids": [f.task],
                "base_branch": "main",
                "completion": "review",
                "auto_fix": false,
            })),
            None,
        )
        .unwrap();
    run.state = JobRunState::Running;
    run.pid = Some(std::process::id());
    super::published_owner::save_run(&f, &run);
    orbit_core::app::run::write_run_state(
        f.runtime.stored(),
        &run.run_id,
        &PipelineState::new(
            run.run_id.clone(),
            run.job_id.clone(),
            run.input.clone().unwrap(),
        ),
    )
    .unwrap();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
    let setup = f.action(
        "worktree_setup",
        json!({
            "job_run_id": run.run_id,
            "run_id": run.run_id,
            "task_ids": [f.task],
            "base": "main",
            "base_sync": "remote",
        }),
    );
    super::published_owner::checkpoint(&f, &run.run_id, 0, "worktree", setup.clone());
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    f.branch = setup["head_ref"].as_str().unwrap().into();
    std::fs::write(
        checkout.join("qa-inventory.txt"),
        "inventory awaiting repair\n",
    )
    .unwrap();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                execution_summary: Some(
                    "Outcome: success\nChanges: prepare candidate inventory.\n\
                     Assessment: host checks required."
                        .into(),
                ),
                ..Default::default()
            },
        )
        .unwrap();
    let commit = f.action(
        "git_commit",
        json!({
            "job_run_id": run.run_id,
            "scope": "all",
            "workspace_path": checkout,
            "base_sha": setup["base_sha"],
            "base_ref": setup["base_ref"],
        }),
    );
    super::published_owner::checkpoint(&f, &run.run_id, 1, "commit", commit);
    let validation = json!({
        "job_run_id": run.run_id,
        "completed_task_ids": [f.task],
        "workspace_path": checkout,
        "base_sha": setup["base_sha"],
        "base_ref": setup["base_ref"],
    });
    let error = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&f.runtime),
        "candidate_validate",
        &json!({}),
        &validation,
        false,
        &HashMap::new(),
        None,
    )
    .unwrap_err();
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &run.run_id)
        .unwrap()
        .unwrap();
    state.record_step(8, JobRunState::Failed, None, Some(json!(error.to_string())));
    orbit_core::app::run::write_run_state(f.runtime.stored(), &run.run_id, &state).unwrap();
    f.source = run.clone();
    block_fixture_task(&f);

    std::fs::write(
        checkout.join("qa-fixed.txt"),
        "retained QA inventory repair\n",
    )
    .unwrap();
    let handoff = f.action(
        "pr_failure_handoff",
        json!({
            "run_id": run.run_id,
            "failed_step_id": "validate",
            "activity_name": "candidate_validate",
            "error_code": "execution",
            "error_message": error.to_string(),
            "job_input": run.input,
            "pipeline": state.pipeline,
        }),
    );
    assert_eq!(handoff["decision"], "blocked_failure_pr");
    state.record_failure_activity(
        "pr_failure_handoff".into(),
        "validate".into(),
        handoff.clone(),
    );
    orbit_core::app::run::write_run_state(f.runtime.stored(), &run.run_id, &state).unwrap();
    f.head = handoff["head_sha"].as_str().unwrap().into();
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefName"] = json!(f.branch);
    answer["headRefOid"] = json!(f.head);
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    run = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &run.run_id).unwrap();
    run.state = JobRunState::Failed;
    run.pid = None;
    run.finished_at = Some(Utc::now());
    super::published_owner::save_run(&f, &run);
    f.source = run;
    f.state = state;
    git(&f.repo, &["worktree", "remove", checkout.to_str().unwrap()]);
    git(&f.repo, &["branch", "-D", &f.branch]);
    f
}

/// A blocked task whose failed run published a `[BLOCKED]` pull request
/// through its failure handoff that `requeue` can adopt (a valid handoff
/// receipt binds the candidate) gets the requeue route on `resume_delivery`
/// refusals for both an operator and a resident cycle, without writing anything.
fn blocked_handoff_publication_refusal_names_the_requeue_route() {
    let f = unsettled_handoff_fixture();
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();

    let message = operator_resume_delivery_refusal(&f);
    assert!(message.contains("source repair refused"), "{message}");
    assert!(message.contains(REQUEUE_ROUTE), "{message}");
    assert!(!message.contains("has no published candidate"), "{message}");

    let (_, broker) = resident_recovery_cycle(&f);
    let refused = format!("{:?}", resident_resume_delivery(&f, &broker).unwrap_err());
    assert!(refused.contains("source repair refused"), "{refused}");
    assert!(refused.contains(REQUEUE_ROUTE), "{refused}");
    assert!(!refused.contains("has no published candidate"), "{refused}");
    assert_eq!(task::get_task(f.runtime.stored(), &f.task).unwrap(), task);
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
        history
    );

    let requeued = super::handoff_requeue::requeue(&f, false).unwrap();
    assert_eq!(requeued["resumes"]["source"], "failure_handoff");
}

/// The task's bundle lock, which `orbit-store` holds exclusively while it
/// writes the task.
fn task_bundle_lock_file(f: &Fixture) -> PathBuf {
    let registry =
        TaskRegistryStore::open(&task_registry_path(&f.runtime.base().global_root())).unwrap();
    let bundle = registry
        .canonical_task_bundle_path(&f.runtime.base().workspace_id().unwrap(), &f.task)
        .unwrap();
    let target = orbit_store::test_support::bundle_lock_target(&bundle);
    let name = target.file_name().unwrap().to_str().unwrap();
    target.with_file_name(format!(".{name}.lock"))
}

/// A refused `resume_delivery` asks the remote (`git ls-remote`) and the forge
/// (`gh`) whether the blocked task has an adoptable `[BLOCKED]` handoff. Those
/// asks must run after the task write lock is released. Each one first tries
/// the task's bundle lock from its own process, with `flock(2)` as a writer
/// takes it: a lock the refusal still holds makes the attempt log `held`.
fn refused_resume_delivery_checks_remote_and_forge_without_the_task_lock() {
    let f = unsettled_handoff_fixture();
    let lock = task_bundle_lock_file(&f).display().to_string();
    let log = f._root.path().join("lock-probes.log");
    let log_path = log.display().to_string();
    let bin = f._root.path().join("bin");
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file() && !path.starts_with(&bin))
        .unwrap();
    let probe = format!(
        concat!(
            "perl -MFcntl=:flock -e 'open(my $f, \">>\", $ARGV[0]) or exit 2; ",
            "exit(flock($f, LOCK_EX | LOCK_NB) ? 0 : 1)' '{}'"
        ),
        lock
    );
    // Wrap the fake `gh` and the real `git`: each probes the lock, then runs
    // the program it stands for.
    let gh_handoff = bin.join("gh-handoff");
    std::fs::rename(bin.join("gh"), &gh_handoff).unwrap();
    let gh = format!(
        concat!(
            "#!/bin/sh\n",
            "if {probe}; then echo 'gh free' >> '{log}'; else echo 'gh held' >> '{log}'; fi\n",
            "exec '{gh}' \"$@\"\n",
        ),
        probe = probe,
        log = log_path,
        gh = gh_handoff.display(),
    );
    let git = format!(
        concat!(
            "#!/bin/sh\n",
            "if [ \"$1\" = ls-remote ]; then ",
            "if {probe}; then echo 'git ls-remote free' >> '{log}'; ",
            "else echo 'git ls-remote held' >> '{log}'; fi; fi\n",
            "exec '{git}' \"$@\"\n",
        ),
        probe = probe,
        log = log_path,
        git = real_git.display(),
    );
    use std::os::unix::fs::PermissionsExt;
    for (name, body) in [("gh", gh), ("git", git)] {
        let script = bin.join(name);
        std::fs::write(&script, body).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let message = operator_resume_delivery_refusal(&f);
    assert!(message.contains(REQUEUE_ROUTE), "{message}");
    let probes = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        probes.contains("gh ") && probes.contains("git ls-remote "),
        "the refusal did not reach the forge and remote checks:\n{probes}"
    );
    assert!(
        !probes.contains("held"),
        "the task write lock was held during a forge or remote check:\n{probes}"
    );
}

/// When `requeue` cannot adopt a published candidate (no binding handoff
/// receipt, changed specification after handoff, or pipeline publication
/// without a handoff receipt), `resume_delivery` refusals keep the original
/// error without naming `requeue`, and write nothing.
fn unbound_handoff_publication_refusal_does_not_name_the_requeue_route() {
    // 1. A `[BLOCKED]` handoff marker with no valid binding receipt (`requeue` refuses).
    {
        let f = held_completion_fixture();
        let mut state = strip_publication_evidence(&f);
        state.record_failure_activity(
            "pr_failure_handoff".into(),
            "implement".into(),
            json!({
                "phase": "failure_handoff",
                "decision": "blocked_failure_pr",
                "pr_number": "17",
            }),
        );
        orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state)
            .unwrap();
        block_fixture_task(&f);
        let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();

        let message = operator_resume_delivery_refusal(&f);
        assert!(message.contains("source repair refused"), "{message}");
        assert!(!message.contains(REQUEUE_ROUTE), "{message}");

        let (_, broker) = resident_recovery_cycle(&f);
        let refused = format!("{:?}", resident_resume_delivery(&f, &broker).unwrap_err());
        assert!(refused.contains("source repair refused"), "{refused}");
        assert!(!refused.contains(REQUEUE_ROUTE), "{refused}");
        assert_eq!(task::get_task(f.runtime.stored(), &f.task).unwrap(), task);
        assert_eq!(
            task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
            history
        );
    }

    // 2. A `[BLOCKED]` handoff PR whose task specification changed after publication.
    {
        let spec_changed = unsettled_handoff_fixture();
        task::update_task_with_identity(
            &spec_changed.runtime,
            &spec_changed.task,
            orbit_core::app::task::TaskUpdateParams {
                description: Some("Changed description after handoff".into()),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        let message = operator_resume_delivery_refusal(&spec_changed);
        assert!(message.contains("source repair refused"), "{message}");
        assert!(!message.contains(REQUEUE_ROUTE), "{message}");
        let (_, broker) = resident_recovery_cycle(&spec_changed);
        let refused = format!(
            "{:?}",
            resident_resume_delivery(&spec_changed, &broker).unwrap_err()
        );
        assert!(refused.contains("source repair refused"), "{refused}");
        assert!(!refused.contains(REQUEUE_ROUTE), "{refused}");
    }

    // 3. A failed run without settled final recovery that published through its
    //    own pipeline (no failure-handoff receipt).
    {
        let mut pipeline_only = held_completion_fixture();
        pipeline_only.source.state = JobRunState::Failed;
        super::published_owner::save_run(&pipeline_only, &pipeline_only.source);
        block_fixture_task(&pipeline_only);
        let message = operator_resume_delivery_refusal(&pipeline_only);
        assert!(message.contains("source repair refused"), "{message}");
        assert!(!message.contains(REQUEUE_ROUTE), "{message}");
        let (_, broker) = resident_recovery_cycle(&pipeline_only);
        let refused = format!(
            "{:?}",
            resident_resume_delivery(&pipeline_only, &broker).unwrap_err()
        );
        assert!(refused.contains("source repair refused"), "{refused}");
        assert!(!refused.contains(REQUEUE_ROUTE), "{refused}");
    }
}

/// The unpublished run's refusal names the requeue route only when requeue is
/// the way forward: another delivery run for the task keeps the original
/// refusal, as does a source that is not the task's own run.
fn unrelated_source_repair_refusal_does_not_name_the_requeue_route() {
    let f = held_completion_fixture();
    let state = strip_publication_evidence(&f);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    block_fixture_task(&f);
    assert!(operator_resume_delivery_refusal(&f).contains(REQUEUE_ROUTE));

    // The same unpublished run, now with an active delivery for the task.
    let active = orbit_core::test_support::EngineHost::new(&f.runtime)
        .insert_job_run(
            "task_pr_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_ids": [f.task]})),
            None,
        )
        .unwrap();
    let message = operator_resume_delivery_refusal(&f);
    assert!(message.contains("source repair refused"), "{message}");
    assert!(!message.contains(REQUEUE_ROUTE), "{message}");
    let (_, broker) = resident_recovery_cycle(&f);
    let refused = format!("{:?}", resident_resume_delivery(&f, &broker).unwrap_err());
    assert!(!refused.contains(REQUEUE_ROUTE), "{refused}");

    // An unbound, still-live delivery run of this task.
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.task.resume_delivery",
        json!({
            "id": f.task, "run_id": active.run_id,
            "diagnosis": "Publish the unpushed change",
        }),
    )
    .unwrap_err()
    .to_string();
    assert!(!error.contains(REQUEUE_ROUTE), "{error}");
}

/// A settled claim is history: requeue ignores it, so the refusal of an
/// unpublished owner-local run still names the requeue route. An unsettled
/// claim keeps the original refusal. Neither request writes task or run state.
fn settled_claim_history_keeps_the_requeue_route() {
    let f = held_completion_fixture();
    let state = strip_publication_evidence(&f);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    block_fixture_task(&f);
    for phase in ["failed", "revoked", "landed"] {
        external_merge_fixture::Fixture::insert_claim(
            &f.runtime,
            &f.task,
            &format!("jrun-settled-{phase}"),
            phase,
        );
    }
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let run =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &f.source.run_id).unwrap();

    let message = operator_resume_delivery_refusal(&f);
    assert!(message.contains(REQUEUE_ROUTE), "{message}");
    let (_, broker) = resident_recovery_cycle(&f);
    let refused = format!("{:?}", resident_resume_delivery(&f, &broker).unwrap_err());
    assert!(refused.contains(REQUEUE_ROUTE), "{refused}");

    // An unsettled claim for the same task keeps the original refusal.
    external_merge_fixture::Fixture::insert_claim(&f.runtime, &f.task, "jrun-unsettled", "running");
    let message = operator_resume_delivery_refusal(&f);
    assert!(message.contains("active execution claim"), "{message}");
    assert!(!message.contains(REQUEUE_ROUTE), "{message}");
    let refused = format!("{:?}", resident_resume_delivery(&f, &broker).unwrap_err());
    assert!(!refused.contains(REQUEUE_ROUTE), "{refused}");

    assert_eq!(task::get_task(f.runtime.stored(), &f.task).unwrap(), task);
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
        history
    );
    assert_eq!(
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &f.source.run_id).unwrap(),
        run
    );
}

fn setup_fake_codex_implement_pipeline(f: &mut Fixture, captured_prompt: &std::path::Path) {
    use orbit_types::workflow::ExecutorSandboxKind;
    use std::os::unix::fs::PermissionsExt;

    let global = f._root.path().join("global");
    // Preserve the source run's original step layout via snapshot before
    // updating `task_pr_pipeline.yaml` to run `implement_bundle` after `resume_candidate`.
    let jobs_dir = global.join("resources/jobs");
    let source_yaml = std::fs::read_to_string(jobs_dir.join("task_pr_pipeline.yaml")).unwrap();
    let job_runs_dir = &f.runtime.base().paths().job_runs_dir;
    std::fs::create_dir_all(job_runs_dir).unwrap();
    std::fs::write(
        job_runs_dir.join(format!("{}.job.yaml", f.source.run_id)),
        &source_yaml,
    )
    .unwrap();

    let activities_dir = global.join("resources/activities");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets/activities/agent_implement.yaml"),
        activities_dir.join("agent_implement.yaml"),
    )
    .unwrap();

    let codex_path = f._root.path().join("bin/codex");
    let envelope = json!({
        "schemaVersion": 1,
        "status": "success",
        "result": {"summary": "applied operator diagnosis repair"},
        "error": null
    })
    .to_string();
    std::fs::write(
        &codex_path,
        format!(
            "#!/bin/sh\ncat > '{}'\ncat <<'STDOUT'\n{envelope}\nSTDOUT\n",
            captured_prompt.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&codex_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut executor: orbit_types::resource::ExecutorResource = serde_yaml::from_str(
        &std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/executors/codex.yaml"),
        )
        .unwrap(),
    )
    .unwrap();
    executor.spec.command = Some(codex_path.display().to_string());
    executor.spec.sandbox = Some(ExecutorSandboxKind::Off);
    f.runtime
        .stored()
        .upsert_executor_def(&executor.spec.into_executor_def(executor.metadata.name))
        .unwrap();

    let repair_yaml = "schemaVersion: 2\nkind: Job\nmetadata:\n  name: task_pr_pipeline\nspec:\n  state: enabled\n  task_delivery: {}\n  steps:\n    - {id: worktree, target: 'activity:worktree_setup', default_input: {task_ids: '{{ input.task_ids }}', base: '{{ input.base_branch }}', base_sync: '{{ input.base_sync }}'}}\n    - {id: resume_candidate, target: 'activity:candidate_resume', default_input: {job_run_id: '{{ steps.worktree.output.job_run_id }}', task_ids: '{{ input.task_ids }}', workspace_path: '{{ steps.worktree.output.workspace_path }}', base_sha: '{{ steps.worktree.output.base_sha }}', prior_job_run_id: '{{ steps.worktree.output.prior_job_run_id }}'}}\n    - id: implement_bundle\n      when: \"{{ steps.resume_candidate.output.implement }} == true\"\n      loop:\n        items: \"{{ input.task_ids }}\"\n        max_iterations: 1\n        steps:\n          - id: implement_one\n            target: activity:agent_implement\n            default_input:\n              task_id: \"{{ item }}\"\n              workspace_path: \"{{ steps.worktree.output.workspace_path }}\"\n              repo_root: \"{{ steps.worktree.output.workspace_path }}\"\n              base_sha: \"{{ steps.worktree.output.base_sha }}\"\n              resume_candidate: \"{{ steps.resume_candidate.output.repair }}\"\n";
    std::fs::write(jobs_dir.join("task_pr_pipeline.yaml"), repair_yaml).unwrap();
    // Stub out the spawned worker launcher with exit 0; the test runs the worker in-process.
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
}

fn execute_pending_repair_worker(f: &Fixture, run_id: &str) {
    let mut run = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), run_id).unwrap();
    run.state = JobRunState::Pending;
    run.started_at = None;
    run.finished_at = None;
    run.duration_ms = None;
    run.pid = None;
    run.pid_start_time = None;
    f.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run()
                .put(&f.runtime.base().workspace_id().unwrap(), &run, None)
        })
        .unwrap();
    orbit_core::app::run::execute_pipeline_run_worker(&f.runtime, run_id)
        .expect("repair worker should execute worktree, candidate_resume and agent_implement");
}

fn assert_captured_prompt_carries_diagnosis(
    captured_prompt: &std::path::Path,
    diagnosis: &str,
    excluded: &[&str],
) {
    let prompt = std::fs::read_to_string(captured_prompt)
        .expect("agent_implement must invoke codex and capture the prompt");
    assert!(
        prompt.contains(diagnosis),
        "repair agent prompt must contain operator diagnosis `{diagnosis}`; got:\n{prompt}"
    );
    let envelope: Value = prompt
        .lines()
        .find_map(|line| {
            serde_json::from_str::<Value>(line)
                .ok()
                .filter(|v| v.get("schemaVersion").is_some() && v["input"].is_object())
        })
        .expect("repair agent prompt must contain the execution envelope JSON");
    let resume_output = envelope["input"]["resume_candidate"]["output"]
        .as_str()
        .expect("resume_candidate.output must carry the repair prompt payload");
    assert!(resume_output.contains(diagnosis), "got:\n{resume_output}");
    for forbidden in excluded {
        assert!(
            !resume_output.contains(forbidden),
            "unexpected content `{forbidden}` in repair diagnosis payload: {resume_output}"
        );
    }
}

fn held_review_task_diagnosis_reaches_agent_prompt_and_spends_budget() {
    use orbit_core::app::task::TaskUpdateParams;
    use orbit_engine::ReviewGate;
    use orbit_types::workflow::{PR_AUTO_FIX_BUDGET, source_repair_reservations};

    let mut f = held_completion_fixture();
    let captured_prompt = f._root.path().join("captured-agent-prompt.txt");
    setup_fake_codex_implement_pipeline(&mut f, &captured_prompt);

    let inert_comment = "Inert comment only: should neither trigger nor rewrite repair";
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            comment: Some(inert_comment.into()),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
    let runs_before = orbit_core::app::run::job_history(&f.runtime, "task_pr_pipeline")
        .unwrap()
        .len();
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );
    assert!(
        source_repair_reservations(&task::get_task_history(f.runtime.stored(), &f.task).unwrap())
            .unwrap()
            .is_empty(),
        "a task comment alone must not record a repair or spend budget"
    );

    let diagnosis =
        "Operator diagnosis: fix visibility in source.txt without replacing PR #17 [held-diag-42].";
    let binding = f.inspect();
    let mut submit = f.submit(binding);
    submit["source_repair"]["diagnosis"] = json!(diagnosis);
    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        submit,
    )
    .unwrap();
    let repair_run_id = admitted["run_id"].as_str().unwrap();
    f.wait(repair_run_id);

    // Posting another comment after submission must not alter the admitted repair.
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            comment: Some("Post-submit inert comment".into()),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();

    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let reservations = source_repair_reservations(&history).unwrap();
    assert_eq!(reservations.len(), 1);
    assert_eq!(reservations[0].diagnosis, diagnosis);
    assert_eq!(reservations[0].attempt, 1);
    assert_eq!(reservations[0].binding.pull_request, "17");

    // Verify PR budget decreased by 1 by spending the remaining attempts, one
    // through `admit_pr_auto_fix` and the rest as notes written before the
    // typed decision, then driving one more admission.
    assert_eq!(
        orbit_core::app::run::job_history(&f.runtime, "task_pr_pipeline")
            .unwrap()
            .len(),
        runs_before + 1
    );
    let admit = |head_sha: String| {
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .admit_pr_auto_fix(&orbit_engine::PrAutoFixRequest {
                run_id: repair_run_id.into(),
                task_ids: vec![f.task.clone()],
                pr_number: "17".into(),
                head_sha,
                blocker: orbit_types::workflow::PrAutoFixBlocker::FailedChecks,
                allowed_crews: Value::Null,
                failure: None,
                landed_repair_applied: false,
            })
            .unwrap()
    };
    let earlier_head = "e".repeat(40);
    let orbit_engine::PrAutoFixAdmission::Decided {
        decision: orbit_types::workflow::PrAutoFixDecision::Admit(admitted),
        source_repairs: 1,
    } = admit(earlier_head.clone())
    else {
        panic!("two repairs remain after the source repair");
    };
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let recorded = history
        .iter()
        .rfind(|entry| entry.event == orbit_types::workflow::PR_AUTO_FIX_ADMITTED_EVENT)
        .unwrap();
    assert_eq!(
        recorded.note.as_deref().unwrap(),
        format!(
            concat!(
                r#"{{"pr_number":"17","head_sha":"{}","blocker":"failed_checks","attempt":{},"#,
                r#""budget":{},"run_id":"{}","crew":"{}","crew_source":"{}"}}"#,
            ),
            earlier_head,
            admitted.attempt,
            admitted.budget,
            repair_run_id,
            admitted.crew,
            admitted.crew_source
        ),
        "the note keeps the bytes written before the typed decision"
    );
    assert_eq!(
        recorded.decision,
        Some(orbit_types::task::TaskDecision::PrAutoFixAdmitted(admitted))
    );
    let legacy_attempts: Vec<_> = (0..(PR_AUTO_FIX_BUDGET - 2))
        .map(|i| orbit_types::task::TaskHistoryEntry {
            actor: None,
            at: Utc::now(),
            by: "system".into(),
            event: orbit_types::workflow::PR_AUTO_FIX_ADMITTED_EVENT.into(),
            note: Some(
                json!({
                    "pr_number": "17",
                    "head_sha": format!("{i:040x}"),
                    "blocker": "failed_checks",
                    "attempt": i + 2,
                    "budget": PR_AUTO_FIX_BUDGET,
                    "run_id": format!("autofix-{i}"),
                    "crew": "fixture",
                    "crew_source": "fixture"
                })
                .to_string(),
            ),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: None,
            surface: None,
            caller: None,
        })
        .collect();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: legacy_attempts,
                ..Default::default()
            },
        )
        .unwrap();
    let admission = admit(f.head.clone());
    assert!(
        matches!(
            admission,
            orbit_engine::PrAutoFixAdmission::Decided {
                decision: orbit_types::workflow::PrAutoFixDecision::Exhausted(_),
                source_repairs: 1,
            }
        ),
        "expected PR auto-fix admission to be exhausted after the spent source repair: {admission:?}"
    );

    execute_pending_repair_worker(&f, repair_run_id);
    assert_captured_prompt_carries_diagnosis(
        &captured_prompt,
        diagnosis,
        &[inert_comment, "Post-submit inert comment"],
    );
    assert_eq!(
        source_repair_reservations(&task::get_task_history(f.runtime.stored(), &f.task).unwrap())
            .unwrap()
            .len(),
        1
    );
}

/// A completion retry of `f.source` that stopped `Held` under `code`, reusing the
/// source's published checkpoints and original job definition snapshot. The
/// task stays bound to `f.source`.
fn insert_held_retry(f: &Fixture, input: Value, code: DeliveryRefusal) -> JobRun {
    let mut retry = orbit_core::test_support::EngineHost::new(&f.runtime)
        .insert_job_run(
            "task_pr_pipeline",
            2,
            Utc::now() + chrono::Duration::seconds(1),
            Some(input),
            Some(f.source.run_id.clone()),
        )
        .unwrap();
    // Preserve the original catalog definition snapshot for the retry as well.
    let job_runs_dir = &f.runtime.base().paths().job_runs_dir;
    std::fs::create_dir_all(job_runs_dir).unwrap();
    let source_snapshot = job_runs_dir.join(format!("{}.job.yaml", f.source.run_id));
    if !source_snapshot.exists() {
        std::fs::copy(
            f._root
                .path()
                .join("global/resources/jobs/task_pr_pipeline.yaml"),
            &source_snapshot,
        )
        .unwrap();
    }
    std::fs::copy(
        &source_snapshot,
        job_runs_dir.join(format!("{}.job.yaml", retry.run_id)),
    )
    .unwrap();
    retry.state = JobRunState::Held;
    retry.finished_at = Some(Utc::now() + chrono::Duration::seconds(2));
    f.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run()
                .put(&f.runtime.base().workspace_id().unwrap(), &retry, None)
        })
        .unwrap();
    let mut retry_state = f.state.clone();
    retry_state.run_id = retry.run_id.clone();
    orbit_core::app::run::write_run_state(f.runtime.stored(), &retry.run_id, &retry_state).unwrap();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .complete_job_run_step(
            &retry.run_id,
            &JobRunStepParams {
                step_index: 6,
                target_type: JobTargetType::Job,
                target_id: retry.job_id.clone(),
                state: JobRunState::Held,
                started_at: retry.created_at,
                finished_at: retry.finished_at.unwrap(),
                duration_ms: None,
                exit_code: None,
                lock_wait_ms: None,
                agent_response_json: None,
                error_code: Some(code.error_code().into()),
                error_message: Some(format!("auto_fix_stopped: {}", code.error_code())),
            },
        )
        .unwrap();
    retry
}

fn held_completion_retry_on_review_task_carries_diagnosis_and_follows_pushed_head() {
    use orbit_types::workflow::{
        PR_AUTO_FIX_PUSHED_EVENT, PrAutoFixBlocker, PrAutoFixPush, source_repair_reservations,
    };

    let mut f = held_completion_fixture();
    let captured_prompt = f._root.path().join("captured-retry-prompt.txt");
    setup_fake_codex_implement_pipeline(&mut f, &captured_prompt);

    // Advance the branch via an auto-fix push recorded on a completion retry run R2.
    std::fs::write(f.repo.join("source.txt"), "auto-fix attempt before hold\n").unwrap();
    git(&f.repo, &["add", "source.txt"]);
    git(&f.repo, &["commit", "-qm", "auto-fix repair"]);
    let advanced_head = git(&f.repo, &["rev-parse", "HEAD"]);
    git(&f.repo, &["push", "-q", "origin", &f.branch]);
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(advanced_head);
    std::fs::write(&f.answer, answer.to_string()).unwrap();

    let retry = insert_held_retry(
        &f,
        json!({"task_ids":[f.task],"completion":"done","auto_fix":true}),
        DeliveryRefusal::RepairDispatched,
    );
    let push_note = serde_json::to_string(&PrAutoFixPush {
        pr_number: "17".into(),
        from_head_sha: f.head.clone(),
        to_head_sha: advanced_head.clone(),
        blocker: PrAutoFixBlocker::FailedChecks,
        run_id: retry.run_id.clone(),
    })
    .unwrap();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![orbit_types::task::TaskHistoryEntry {
                    actor: None,
                    at: Utc::now(),
                    by: "system".into(),
                    event: PR_AUTO_FIX_PUSHED_EVENT.into(),
                    note: Some(push_note),
                    from_status: None,
                    to_status: None,
                    operation_id: None,
                    decision: None,
                    surface: None,
                    caller: None,
                }],
                ..Default::default()
            },
        )
        .unwrap();
    // task.job_run_id remains bound to the checkpoint owner f.source.run_id, while
    // the held run presented to the operator is `retry.run_id`.
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task)
            .unwrap()
            .job_run_id
            .as_deref(),
        Some(f.source.run_id.as_str())
    );

    let inspect_req = json!({
        "id": retry.run_id,
        "source_repair": {"action": "inspect", "task_id": f.task}
    });
    let inspected = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        inspect_req,
    )
    .unwrap();
    assert_eq!(inspected["binding"]["source_run_id"], retry.run_id);
    assert_eq!(inspected["binding"]["head_sha"], advanced_head);

    let diagnosis =
        "Operator diagnosis on held retry: update test fixture threshold [retry-diag-7].";
    let submit_req = json!({
        "id": retry.run_id,
        "source_repair": {
            "action": "submit",
            "task_id": f.task,
            "request_key": "held-retry-1",
            "binding": inspected["binding"],
            "diagnosis": diagnosis
        }
    });
    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        submit_req,
    )
    .unwrap();
    let repair_run_id = admitted["run_id"].as_str().unwrap();
    f.wait(repair_run_id);

    let reservations =
        source_repair_reservations(&task::get_task_history(f.runtime.stored(), &f.task).unwrap())
            .unwrap();
    assert_eq!(reservations.len(), 1);
    assert_eq!(reservations[0].diagnosis, diagnosis);
    assert_eq!(reservations[0].attempt, 1);

    execute_pending_repair_worker(&f, repair_run_id);
    assert_captured_prompt_carries_diagnosis(&captured_prompt, diagnosis, &[]);
}

fn held_review_task_empty_plan_refuses_naming_missing_plan_and_update_call() {
    use orbit_core::app::task::TaskUpdateParams;
    use orbit_types::workflow::source_repair_reservations;

    for missing in ["", "To be authored by executing agent at start time."] {
        let f = held_completion_fixture();
        task::update_task_with_identity(
            &f.runtime,
            &f.task,
            TaskUpdateParams {
                plan: Some(missing.into()),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        let binding = f.inspect();
        let history_before = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        let runs_before = orbit_core::app::run::job_history(&f.runtime, "task_pr_pipeline")
            .unwrap()
            .len();

        let error = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            f.submit(binding.clone()),
        )
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("execution plan") && error.contains("orbit.task.update"),
            "refusal must name missing plan and one-call fix: {error}"
        );
        assert_eq!(
            task::get_task(f.runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Review
        );
        assert_eq!(
            task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
            history_before
        );
        assert_eq!(
            orbit_core::app::run::job_history(&f.runtime, "task_pr_pipeline")
                .unwrap()
                .len(),
            runs_before
        );

        // Apply the named one-call fix and confirm the submission now succeeds.
        orbit_core::adapter::tool_execution::run_tool(
            &f.runtime,
            "orbit.task.update",
            json!({"id": f.task, "plan": "Apply operator diagnosis and revalidate PR #17"}),
        )
        .unwrap();
        let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            f.submit(f.inspect()),
        )
        .unwrap();
        f.wait(admitted["run_id"].as_str().unwrap());
        assert_eq!(
            source_repair_reservations(
                &task::get_task_history(f.runtime.stored(), &f.task).unwrap()
            )
            .unwrap()
            .len(),
            1
        );
    }
}

/// The owner `f.source` held as `delivery_completion_budget_expired`, then the
/// drain's out-of-run auto-fix hand-back held as `delivery_repair_dispatched`.
fn owner_held_with_handback_held() -> (Fixture, JobRun) {
    let f = held_completion_fixture_with(DeliveryRefusal::CompletionBudgetExpired);
    let handback = insert_held_retry(
        &f,
        json!({
            "task_ids": [f.task],
            "completion": "done",
            "auto_fix": true,
            "footprint_deferred": true,
            "out_of_run_auto_fix": {
                "pr_number": "17",
                "blocker": "failed_checks",
                "head_sha": f.head,
                "source_run_id": f.source.run_id,
                "drain_run_id": "drain-1",
            },
        }),
        DeliveryRefusal::RepairDispatched,
    );
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task)
            .unwrap()
            .job_run_id
            .as_deref(),
        Some(f.source.run_id.as_str()),
        "a resume leaves the task bound to the owner"
    );
    (f, handback)
}

fn handback_request(f: &Fixture, run_id: &str, action: &str) -> Value {
    json!({"id": run_id, "source_repair": {"action": action, "task_id": f.task}})
}

fn spend_pr_auto_fix_budget(f: &Fixture) {
    use orbit_types::workflow::{PR_AUTO_FIX_ADMITTED_EVENT, PR_AUTO_FIX_BUDGET};
    let entries = (0..PR_AUTO_FIX_BUDGET)
        .map(|i| orbit_types::task::TaskHistoryEntry {
            actor: None,
            at: Utc::now(),
            by: "system".into(),
            event: PR_AUTO_FIX_ADMITTED_EVENT.into(),
            note: Some(
                json!({
                    "pr_number": "17",
                    "head_sha": format!("{i:040x}"),
                    "blocker": "failed_checks",
                    "attempt": i + 1,
                    "budget": PR_AUTO_FIX_BUDGET,
                    "run_id": format!("autofix-{i}"),
                    "crew": "fixture",
                    "crew_source": "fixture"
                })
                .to_string(),
            ),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: None,
            surface: None,
            caller: None,
        })
        .collect();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: entries,
                ..Default::default()
            },
        )
        .unwrap();
}

fn held_owner_and_held_auto_fix_handback_admit_repair_on_the_handback() {
    let (f, handback) = owner_held_with_handback_held();
    let inspected = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        handback_request(&f, &handback.run_id, "inspect"),
    )
    .unwrap();
    assert_eq!(inspected["binding"]["source_run_id"], handback.run_id);
    assert_eq!(inspected["binding"]["head_sha"], f.head);
    let mut submit = handback_request(&f, &handback.run_id, "submit");
    submit["source_repair"]["binding"] = inspected["binding"].clone();
    submit["source_repair"]["request_key"] = json!("handback-1");
    submit["source_repair"]["diagnosis"] = json!("Repair the held hand-back's published head.");
    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        submit,
    )
    .unwrap();
    assert_eq!(admitted["retry_source_run_id"], handback.run_id);
}

/// A review task whose auto-fix stopped leaves its delivery run `held`. An
/// operator holding the override resumes it outside a resident cycle, and the
/// reservation records the operator and diagnosis; a caller without the
/// override is refused with a reason naming the command, writing nothing.
fn operator_resumes_held_auto_fix_stopped_review_task_without_a_resident_cycle() {
    use orbit_types::tool::McpCapability;

    let (f, handback) = owner_held_with_handback_held();
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );
    let input = json!({
        "id": f.task, "run_id": handback.run_id,
        "diagnosis": "Two web tests assert the old drain note; update them",
    });
    let before = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let error = crate::resident_cycle::call(
        &f.runtime,
        "orbit.task.resume_delivery",
        input.clone(),
        McpCapability::Agent,
    )
    .unwrap_err();
    assert!(
        error.contains("orbit.task.recover` with `action: \"resume_delivery\""),
        "{error}"
    );
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
        before
    );

    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.task.resume_delivery",
        input.clone(),
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(admitted["retry_source_run_id"], handback.run_id);
    assert_eq!(admitted["completion"], "review");
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::InProgress
    );
    let reservations =
        source_repair_reservations(&task::get_task_history(f.runtime.stored(), &f.task).unwrap())
            .unwrap();
    let [reservation] = reservations.as_slice() else {
        panic!("one reservation expected: {reservations:?}");
    };
    assert_eq!(reservation.diagnosis, input["diagnosis"]);
    assert_ne!(
        reservation.authorizer_provenance,
        orbit_types::workflow::RESIDENT_SOURCE_REPAIR_PROVENANCE
    );
    assert_eq!(reservation.binding.source_run_id, handback.run_id);

    // The same call replays its recorded run and starts nothing new.
    let replayed = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.task.resume_delivery",
        input,
    )
    .unwrap_or_else(|error| panic!("{error:?}"));
    assert_eq!(replayed["run_id"], admitted["run_id"]);
    assert_eq!(replayed["replayed"], true);
    f.wait(admitted["run_id"].as_str().unwrap());
}

fn held_auto_fix_handback_with_spent_budget_refuses_as_budget_exhausted() {
    let (f, handback) = owner_held_with_handback_held();
    spend_pr_auto_fix_budget(&f);
    let inspected = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        handback_request(&f, &handback.run_id, "inspect"),
    )
    .unwrap();
    let mut submit = handback_request(&f, &handback.run_id, "submit");
    submit["source_repair"]["binding"] = inspected["binding"].clone();
    submit["source_repair"]["request_key"] = json!("handback-spent");
    submit["source_repair"]["diagnosis"] = json!("Repair the held hand-back's published head.");
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        submit,
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("pull request repair budget exhausted"),
        "{error}"
    );
}

fn held_owner_refused_while_its_handback_is_newer_names_the_handback() {
    let (f, handback) = owner_held_with_handback_held();
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        handback_request(&f, &f.source.run_id, "inspect"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("newer execution makes publication association ambiguous")
            && error.contains(&handback.run_id)
            && error.contains("source_repair"),
        "{error}"
    );
}

fn held_run_outside_the_task_lineage_is_still_refused_as_unbound() {
    let f = held_completion_fixture_with(DeliveryRefusal::CompletionBudgetExpired);
    let mut stray = orbit_core::test_support::EngineHost::new(&f.runtime)
        .insert_job_run(
            "task_pr_pipeline",
            2,
            Utc::now() + chrono::Duration::seconds(1),
            Some(json!({"task_ids":[f.task],"completion":"done","auto_fix":true})),
            None,
        )
        .unwrap();
    stray.state = JobRunState::Held;
    stray.finished_at = Some(Utc::now() + chrono::Duration::seconds(2));
    f.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run()
                .put(&f.runtime.base().workspace_id().unwrap(), &stray, None)
        })
        .unwrap();
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        handback_request(&f, &stray.run_id, "inspect"),
    )
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("held publication is no longer the task's bound run"),
        "{error}"
    );
}

fn resident_recovery_cycle(
    f: &Fixture,
) -> (String, orbit_core::runtime::plugin::broker::PluginBroker) {
    use crate::resident_cycle::{call, resident_test_broker};
    use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
    use orbit_types::task::TaskArtifact;
    use orbit_types::tool::McpCapability;

    let workspace = f.runtime.base().workspace_id().unwrap();
    let mandate = task::add_task(
        &f.runtime,
        TaskAddParams {
            title: "[orchestration]: exercise preserved delivery recovery".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    task::update_task_as_human(
        &f.runtime,
        &mandate,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                json!({
                    "schema": "resident.mandate/v1",
                    "goal": "Recover the held delivery",
                    "exit_criteria": ["The candidate passes review"],
                    "workspaces": [workspace],
                    "watch": {"tasks": [f.task]},
                    "crew": "fixture",
                    "cadence": {"heartbeat_minutes": 120}
                })
                .to_string(),
            )],
            ..Default::default()
        },
        "human:operator".into(),
    )
    .unwrap();
    call(
        &f.runtime,
        "orbit.resident.grant",
        json!({"task_id": mandate, "add": ["recover"], "workspaces": [workspace]}),
        McpCapability::Operator,
    )
    .unwrap();
    let run = orbit_core::test_support::EngineHost::new(&f.runtime)
        .insert_job_run(
            "resident_cycle_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_ids": [mandate]})),
            None,
        )
        .unwrap();
    resident::begin_resident_cycle(&f.runtime, &run.run_id, Utc::now()).unwrap();
    let broker = resident_test_broker(&f.runtime, &mandate, &run.run_id);
    (mandate, broker)
}

fn resident_resume_delivery(
    f: &Fixture,
    broker: &orbit_core::runtime::plugin::broker::PluginBroker,
) -> Result<Value, orbit_common::OrbitError> {
    use orbit_core::runtime::plugin::broker::{ForwardCallError, forward_call_with_status};
    use orbit_engine::PluginBrokerHandle;

    let workspace = f.runtime.base().workspace_id().unwrap();
    forward_call_with_status(
        broker.socket_path(),
        "orbit.task.resume_delivery",
        json!({
            "id": f.task, "run_id": f.source.run_id, "workspace": workspace,
            "diagnosis": "Finish the preserved compiler repair on the current base",
        }),
        &std::env::current_dir().unwrap(),
        Some(&workspace),
        "mcp",
    )
    .map_err(|error| match error {
        ForwardCallError::CallerAudit(error) | ForwardCallError::BrokerAudit(error) => error,
    })
}

fn block_fixture_task(f: &Fixture) {
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
}

fn resident_starts_preserved_delivery_on_current_base() {
    use orbit_types::workflow::{SOURCE_REPAIR_KEY, SourceRepairAdmission};

    let f = held_completion_fixture_with_policy(
        DeliveryRefusal::CheckEvidenceInconclusive,
        "before-pr",
    );
    block_fixture_task(&f);
    git(&f.repo, &["checkout", "-q", "main"]);
    std::fs::write(f.repo.join("current-base.txt"), "new current base\n").unwrap();
    git(&f.repo, &["add", "current-base.txt"]);
    git(
        &f.repo,
        &["commit", "-qm", "advance after held publication"],
    );
    git(&f.repo, &["push", "-q", "origin", "main"]);
    let current_base = git(&f.repo, &["rev-parse", "HEAD"]);
    let (mandate, broker) = resident_recovery_cycle(&f);
    let admitted =
        resident_resume_delivery(&f, &broker).unwrap_or_else(|error| panic!("{error:?}"));
    let id = admitted["run_id"].as_str().unwrap();
    assert_eq!(admitted["retry_source_run_id"], f.source.run_id);
    assert_eq!(admitted["completion"], "review");
    let key = admitted["resident_action_key"].as_str().unwrap();
    assert!(
        key.starts_with(&format!("resident:{mandate}:")),
        "{admitted}"
    );
    let run = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), id).unwrap();
    let input = run.input.unwrap();
    let reservation: SourceRepairAdmission =
        serde_json::from_value(input[SOURCE_REPAIR_KEY].clone()).unwrap();
    assert_eq!(reservation.request_key, key);
    assert!(reservation.review.gates_pr());
    assert!(reservation.resident_repair_deadline().is_some());
    assert_eq!(input["completion"], "review");
    assert_eq!(input["auto_fix"], false);

    let refused = resident_resume_delivery(&f, &broker).unwrap_err();
    assert!(
        format!("{refused:?}").contains("resident_recovery_limit"),
        "{refused:?}"
    );
    f.wait(id);
    f.start_actions(id);
    let setup = f.action("worktree_setup", json!({
        "job_run_id": id, "run_id": id, "task_ids": [f.task], "base": "main", "base_sync": "remote",
    }));
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    assert_eq!(setup["base_sha"], current_base);
    let resumed = f.action(
        "candidate_resume",
        json!({
            "job_run_id": id, "task_ids": [f.task], "workspace_path": checkout,
            "base_sha": setup["base_sha"], "prior_job_run_id": f.source.run_id,
        }),
    );
    assert_eq!(resumed["source_sha"], f.head);
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["prior_pull_request"], "17");
    assert_eq!(resumed["implement"], true);
    assert_eq!(
        resumed["repair"]["failed_step_id"],
        "resident_source_repair"
    );
    assert!(checkout.join("current-base.txt").is_file());
    assert_eq!(
        std::fs::read_to_string(checkout.join("source.txt")).unwrap(),
        "candidate needing repair\n"
    );
    std::fs::write(
        checkout.join("source.txt"),
        "candidate repaired on the current base\n",
    )
    .unwrap();
    f.action(
        "git_commit",
        json!({
            "job_run_id": id, "scope": "all", "workspace_path": checkout,
            "base_sha": setup["base_sha"], "base_ref": setup["base_ref"],
        }),
    );
    let validated = f.action(
        "candidate_validate",
        json!({
            "job_run_id": id, "completed_task_ids": [f.task], "workspace_path": checkout,
            "base_sha": setup["base_sha"], "base_ref": setup["base_ref"],
        }),
    );
    assert_eq!(validated["decision"], "passed");
    assert_ne!(git(&checkout, &["rev-parse", "HEAD"]), f.head);
    f.assert_original();

    block_fixture_task(&f);
    let (_, other_mandate) = resident_recovery_cycle(&f);
    let refused = resident_resume_delivery(&f, &other_mandate).unwrap_err();
    assert!(
        format!("{refused:?}").contains("resident_recovery_limit"),
        "{refused:?}"
    );
}

fn drive_resident_leaf_publication(
    f: &Fixture,
    id: &str,
    content: &str,
    validate: bool,
) -> (PathBuf, Value, String) {
    use super::published_owner::checkpoint;

    f.wait(id);
    f.start_actions(id);
    let setup = f.action(
        "worktree_setup",
        json!({"job_run_id": id, "run_id": id, "task_ids": [f.task], "base": "main", "base_sync": "remote"}),
    );
    checkpoint(f, id, 0, "worktree", setup.clone());
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    let resumed = f.action(
        "candidate_resume",
        json!({
            "job_run_id": id, "task_ids": [f.task], "workspace_path": checkout,
            "base_sha": setup["base_sha"], "prior_job_run_id": f.source.run_id,
        }),
    );
    assert_eq!(
        resumed["repair"]["failed_step_id"],
        "resident_source_repair"
    );
    checkpoint(f, id, 6, "resume_candidate", resumed);

    std::fs::write(checkout.join("source.txt"), content).unwrap();
    if validate {
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    execution_summary: Some(
                        "Outcome: success\nChanges: repaired candidate in resident recovery leaf."
                            .into(),
                    ),
                    ..Default::default()
                },
            )
            .unwrap();
    }
    let commit = f.action(
        "git_commit",
        json!({
            "job_run_id": id, "scope": "all", "workspace_path": checkout,
            "base_sha": setup["base_sha"], "base_ref": setup["base_ref"],
        }),
    );
    checkpoint(f, id, 1, "commit", commit);
    let input = json!({
        "job_run_id": id, "completed_task_ids": [f.task], "workspace_path": checkout,
        "head": f.branch, "branch": f.branch, "base": "main",
        "base_ref": setup["base_ref"], "base_sha": setup["base_sha"],
    });
    let prepared = f.action("pr_prepare", input.clone());
    checkpoint(f, id, 2, "prepare_branch", prepared.clone());
    let mut rebase_input = input.clone();
    for (key, value) in prepared.as_object().unwrap() {
        rebase_input[key] = value.clone();
    }
    let synced = f.action("git_rebase", rebase_input);
    checkpoint(f, id, 3, "sync_base", synced);
    if validate {
        let validated = f.action("candidate_validate", input.clone());
        assert_eq!(validated["decision"], "passed");
    }
    let pushed = f.action("git_push", input.clone());
    checkpoint(f, id, 4, "push", pushed);
    let new_head = git(&checkout, &["rev-parse", "HEAD"]);
    assert_ne!(new_head, f.head);
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(new_head);
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    let opened = f.action("pr_open", input.clone());
    assert_eq!(opened["pr_number"], "17");
    assert_eq!(opened["pr_reused"], true);
    checkpoint(f, id, 5, "pr_open", opened);
    (checkout, input, new_head)
}

fn resident_recovery_leaf_publication_is_adopted_by_subsequent_observation() {
    use super::published_owner::save_run;
    use orbit_types::desktop::DesktopTaskSnapshot;
    use orbit_types::task::ExternalRef;
    use orbit_types::tool::{McpCapability, ToolSessionContext};
    use std::collections::BTreeSet;

    {
        let mut f = held_completion_fixture_with_policy(
            DeliveryRefusal::CheckEvidenceInconclusive,
            "before-pr",
        );
        f.enable_final_recovery();
        block_fixture_task(&f);
        let (_, broker) = resident_recovery_cycle(&f);
        let admitted =
            resident_resume_delivery(&f, &broker).unwrap_or_else(|error| panic!("{error:?}"));
        let id = admitted["run_id"].as_str().unwrap().to_string();

        let (checkout, mut promote_input, new_head) = drive_resident_leaf_publication(
            &f,
            &id,
            "resident recovery candidate repaired and published\n",
            true,
        );
        promote_input["pr_number"] = json!("17");
        promote_input["pr_url"] = json!("https://github.com/owner/repository/pull/17");
        promote_input["workspace_path"] = json!(checkout);
        f.action("pr_promote", promote_input);

        let mut leaf_run =
            orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &id).unwrap();
        leaf_run.state = JobRunState::Success;
        leaf_run.finished_at = Some(Utc::now());
        leaf_run.pid = None;
        save_run(&f, &leaf_run);
        let mut leaf_state = orbit_core::app::run::read_run_state(f.runtime.stored(), &id)
            .unwrap()
            .unwrap();
        leaf_state.compact_for_terminal(JobRunState::Success);
        orbit_core::app::run::write_run_state(f.runtime.stored(), &id, &leaf_state).unwrap();

        // 1. Desktop native publication proof with multiple PR external_refs bound to the successful resident leaf.
        let mut refs = task::get_task(f.runtime.stored(), &f.task)
            .unwrap()
            .external_refs;
        refs.insert(
            0,
            ExternalRef {
                system: "github-pr".into(),
                id: "16".into(),
                url: Some("https://github.com/owner/repository/pull/16".into()),
            },
        );
        f.replace_refs(refs);
        let operator = ToolSessionContext {
            effective_capabilities: BTreeSet::from([McpCapability::Operator]),
            ..Default::default()
        };
        let snapshot: DesktopTaskSnapshot =
            task::desktop_task_snapshot(&f.runtime, &f.task, &operator).unwrap();
        assert_eq!(
            snapshot.reviewed_head.as_deref(),
            Some(new_head.as_str()),
            "{:?}",
            snapshot.reviewed_head_reason
        );

        // 2. Subsequent operator source-repair inspection (`observe_source_repair`) on the resident leaf.
        let inspect_req =
            json!({"id": id, "source_repair": {"action": "inspect", "task_id": f.task}});
        let inspected = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            inspect_req.clone(),
        )
        .unwrap_or_else(|error| panic!("resident leaf inspect must succeed: {error}"));
        assert_eq!(inspected["binding"]["source_run_id"], id);
        assert_eq!(inspected["binding"]["head_sha"], new_head);

        // Reject mismatched repair.failed_step_id on the resident recovery leaf.
        let original_leaf_state = orbit_core::app::run::read_run_state(f.runtime.stored(), &id)
            .unwrap()
            .unwrap();
        for bad_step in ["operator_source_repair", "unexpected_step"] {
            let mut mutated = original_leaf_state.clone();
            mutated.pipeline["resume_candidate"]["repair"]["failed_step_id"] = json!(bad_step);
            mutated
                .step_outputs
                .insert(6, mutated.pipeline["resume_candidate"].clone());
            orbit_core::app::run::write_run_state(f.runtime.stored(), &id, &mutated).unwrap();
            let err = orbit_core::adapter::tool_execution::run_tool_as_human(
                &f.runtime,
                "orbit.workflow.run.resume",
                inspect_req.clone(),
            )
            .unwrap_err()
            .to_string();
            assert!(
                err.contains("successful branch adoption disagrees with prior repair admission"),
                "resident leaf must reject {bad_step}: {err}"
            );
        }
        orbit_core::app::run::write_run_state(f.runtime.stored(), &id, &original_leaf_state)
            .unwrap();
    }

    // 3. Operator source-repair run still requires `operator_source_repair`
    //    and rejects `resident_source_repair`.
    {
        let op_f = Fixture::with_policy("before-landing");
        let op_admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
            &op_f.runtime,
            "orbit.workflow.run.resume",
            op_f.submit(op_f.inspect()),
        )
        .unwrap();
        let op_id = op_admitted["run_id"].as_str().unwrap().to_string();
        let op_head = super::generations::publish_and_cancel(&op_f, &op_id, 1);
        let op_inspect_req =
            json!({"id": op_id, "source_repair": {"action": "inspect", "task_id": op_f.task}});
        let op_inspected = orbit_core::adapter::tool_execution::run_tool_as_human(
            &op_f.runtime,
            "orbit.workflow.run.resume",
            op_inspect_req.clone(),
        )
        .unwrap();
        assert_eq!(op_inspected["binding"]["head_sha"], op_head);

        let original_op_state = orbit_core::app::run::read_run_state(op_f.runtime.stored(), &op_id)
            .unwrap()
            .unwrap();
        for bad_step in ["resident_source_repair", "unexpected_step"] {
            let mut mutated = original_op_state.clone();
            mutated.pipeline["resume_candidate"]["repair"]["failed_step_id"] = json!(bad_step);
            mutated
                .step_outputs
                .insert(6, mutated.pipeline["resume_candidate"].clone());
            orbit_core::app::run::write_run_state(op_f.runtime.stored(), &op_id, &mutated).unwrap();
            let err = orbit_core::adapter::tool_execution::run_tool_as_human(
                &op_f.runtime,
                "orbit.workflow.run.resume",
                op_inspect_req.clone(),
            )
            .unwrap_err()
            .to_string();
            assert!(
                err.contains("successful branch adoption disagrees with prior repair admission"),
                "operator repair must reject {bad_step}: {err}"
            );
        }
        orbit_core::app::run::write_run_state(op_f.runtime.stored(), &op_id, &original_op_state)
            .unwrap();
    }

    // 4. Subsequent `owner_published_candidate` after final-recovery requeue of a resident leaf.
    {
        let f2 = held_completion_fixture_with_policy(
            DeliveryRefusal::CheckEvidenceInconclusive,
            "before-pr",
        );
        block_fixture_task(&f2);
        let (_, broker2) = resident_recovery_cycle(&f2);
        let admitted2 =
            resident_resume_delivery(&f2, &broker2).unwrap_or_else(|error| panic!("{error:?}"));
        let id2 = admitted2["run_id"].as_str().unwrap().to_string();
        let (_, _, head2) = drive_resident_leaf_publication(
            &f2,
            &id2,
            "resident recovery candidate requeued\n",
            false,
        );

        // Mark the resident recovery leaf requeued by final recovery, stop it as Failed,
        // and verify `owner_published_candidate` and `candidate_resume` on the successor run adopt it.
        let task2 = task::get_task(f2.runtime.stored(), &f2.task).unwrap();
        let observed2 = task::final_recovery_revision(f2.runtime.stored(), &task2).unwrap();
        let outcome = task::apply_final_recovery(
            &f2.runtime,
            &orbit_core::app::task::FinalRecoveryRequest {
                task_id: f2.task.clone(),
                run_id: id2.clone(),
                observed: observed2,
                repo_root: f2.repo.clone(),
                base_ref: "origin/main".into(),
                completion: orbit_core::app::task::FinalRecoveryCompletion::Review,
                requeue_bound: Default::default(),
            },
            Some(&json!({
                "decision": "requeue",
                "reason": "retry delivery on published resident leaf",
            })),
        )
        .unwrap();
        assert_eq!(
            outcome,
            orbit_core::app::task::FinalRecoveryOutcome::Requeued
        );
        let mut run2 =
            orbit_core::app::run::show_job_run_observed(f2.runtime.stored(), &id2).unwrap();
        run2.state = JobRunState::Failed;
        run2.finished_at = Some(Utc::now());
        run2.pid = None;
        save_run(&f2, &run2);
        let mut state2 = orbit_core::app::run::read_run_state(f2.runtime.stored(), &id2)
            .unwrap()
            .unwrap();
        state2.compact_for_terminal(JobRunState::Failed);
        orbit_core::app::run::write_run_state(f2.runtime.stored(), &id2, &state2).unwrap();

        let (next_run, setup_next) = super::published_owner::next(&f2);
        let checkout_next = PathBuf::from(setup_next["workspace_path"].as_str().unwrap());
        let resumed_next = f2.action(
            "candidate_resume",
            json!({
                "job_run_id": next_run.run_id, "task_ids": [f2.task], "workspace_path": checkout_next,
                "base_sha": setup_next["base_sha"], "prior_job_run_id": id2,
            }),
        );
        assert_eq!(resumed_next["source_run_id"], id2);
        assert_eq!(resumed_next["source_sha"], head2);
        assert_eq!(resumed_next["prior_pull_request"], "17");
    }
}

crate::scenario_table!(
    held_publication_source_repair,
    published_completion_hold_starts_repair_at_published_head,
    unpublished_held_run_cannot_authorize_repair,
    blocked_unpushed_run_refusal_names_the_requeue_route,
    blocked_handoff_publication_refusal_names_the_requeue_route,
    refused_resume_delivery_checks_remote_and_forge_without_the_task_lock,
    unbound_handoff_publication_refusal_does_not_name_the_requeue_route,
    unrelated_source_repair_refusal_does_not_name_the_requeue_route,
    settled_claim_history_keeps_the_requeue_route,
    held_review_task_diagnosis_reaches_agent_prompt_and_spends_budget,
    held_completion_retry_on_review_task_carries_diagnosis_and_follows_pushed_head,
    held_review_task_empty_plan_refuses_naming_missing_plan_and_update_call,
    held_owner_and_held_auto_fix_handback_admit_repair_on_the_handback,
    operator_resumes_held_auto_fix_stopped_review_task_without_a_resident_cycle,
    held_auto_fix_handback_with_spent_budget_refuses_as_budget_exhausted,
    held_owner_refused_while_its_handback_is_newer_names_the_handback,
    held_run_outside_the_task_lineage_is_still_refused_as_unbound,
    resident_starts_preserved_delivery_on_current_base,
    resident_recovery_leaf_publication_is_adopted_by_subsequent_observation,
);

fn operator_only_reworks_a_kept_inline_publication() {
    let (f, _, _) = super::inline_publication::supported_incident();
    let (_, broker) = resident_recovery_cycle(&f);
    resident_resume_delivery(&f, &broker).unwrap_err();
    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.task.resume_delivery",
        json!({
            "id": f.task, "run_id": f.source.run_id,
            "diagnosis": "Repair the failed hosted check on this publication"
        }),
    )
    .unwrap();
    let id = admitted["run_id"].as_str().unwrap();
    f.wait(id);
    assert_eq!(admitted["retry_source_run_id"], f.source.run_id);
}

crate::scenario_table!(
    inline_operator_recovery,
    operator_only_reworks_a_kept_inline_publication
);

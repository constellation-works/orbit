//! Public lifecycle regression: publication, observation failure, requeue, adoption.

use orbit_core::app::task;
use orbit_core::app::task::{FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest};
use orbit_engine::ReviewGate;
use orbit_engine::{Dispatch, HostEnvironment, RunLifecycle};
use orbit_types::workflow::{JobRun, PipelineState};
use std::path::Path;

use super::*;

pub(super) fn save_run(f: &Fixture, run: &JobRun) {
    let mut run = run.clone();
    super::fixture::complete_terminal_timing(&mut run);
    f.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.job_run()
                .put(&f.runtime.base().workspace_id().unwrap(), &run, None)
        })
        .unwrap();
}

pub(super) fn checkpoint(f: &Fixture, run: &str, index: u32, id: &str, output: Value) {
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), run)
        .unwrap()
        .unwrap();
    state.record_step(index, JobRunState::Success, Some(output.clone()), None);
    state.record_pipeline_output(id, output);
    orbit_core::app::run::write_run_state(f.runtime.stored(), run, &state).unwrap();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .complete_job_run_step(
            run,
            &orbit_store::contract::JobRunStepParams {
                step_index: index as usize,
                target_type: orbit_types::workflow::JobTargetType::Activity,
                target_id: id.into(),
                state: JobRunState::Success,
                started_at: Utc::now(),
                finished_at: Utc::now(),
                duration_ms: Some(1),
                exit_code: Some(0),
                lock_wait_ms: None,
                agent_response_json: None,
                error_code: None,
                error_message: None,
            },
        )
        .unwrap();
}

/// Drive real host commit, push and PR opening, using a local Git forge and
/// a deterministic GitHub process adapter. No load or external service is used.
pub(super) fn publication(f: &mut Fixture) -> PathBuf {
    publication_inner(f, false, false, false)
}

pub(super) fn validated_publication(f: &mut Fixture, auto_fix: bool) -> PathBuf {
    publication_inner(f, true, auto_fix, false)
}

fn publication_inner(
    f: &mut Fixture,
    validated: bool,
    auto_fix: bool,
    successful: bool,
) -> PathBuf {
    publication_number(f, validated, auto_fix, successful, "17", false)
}

pub(super) fn publication_number(
    f: &mut Fixture,
    validated: bool,
    auto_fix: bool,
    successful: bool,
    number: &str,
    discarded: bool,
) -> PathBuf {
    publication_at(
        f,
        validated,
        auto_fix,
        successful,
        number,
        discarded,
        "owner/repository",
    )
}

/// Publish as `slug`, the `owner/repository` path the forge reports.
pub(super) fn publication_at(
    f: &mut Fixture,
    validated: bool,
    auto_fix: bool,
    successful: bool,
    number: &str,
    discarded: bool,
    slug: &str,
) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let gh = f._root.path().join("bin/gh");
    let created = f._root.path().join(format!("created-{number}"));
    let denied = f._root.path().join("observation-denied");
    let historical = f._root.path().join("historical-pr.json");
    if discarded {
        std::fs::copy(&f.answer, &historical).unwrap();
    }
    std::fs::write(&gh, format!(r#"#!/bin/sh
printf '%s\n' "$*" >> '{calls}'
case "$1 $2" in
 'pr list') if [ -f '{created}' ]; then printf '['; cat '{answer}'; printf ']'; else printf '[]'; fi;;
 'pr create')
   shift 2
   while [ "$#" -gt 0 ]; do
     case "$1" in --body) printf '%s' "$2" > '{body}'; shift 2;; --draft) shift;; *) shift 2;; esac
   done
   touch '{created}'; echo https://github.com/{slug}/pull/{number};;
 'api repos/{{owner}}/{{repo}}/pulls/{number}')
   [ "$3 $4 $5 $6" = '--method PATCH --silent --raw-field' ] || {{ echo "fake gh: edit: $*" >&2; exit 99; }}
   printf '%s' "${{7#body=}}" > '{body}';;
 'pr ready') [ "$3" = '{number}' ] || exit 99;;
 'pr view')
   if [ -f '{denied}' ]; then echo 'TLS handshake timeout' >&2; exit 1; fi
   case "$3" in
     {number}|https://github.com/{slug}/pull/{number}) cat '{answer}';;
     17) [ -f '{historical}' ] || exit 99; cat '{historical}';;
     *) exit 99;;
   esac;;
 'pr close') [ "$3" = 17 ] && [ -f '{historical}' ] || exit 99
   sed 's/"state":"OPEN"/"state":"CLOSED"/' '{historical}' > '{historical}.closed'
   mv '{historical}.closed' '{historical}';;
 *) echo "fake gh: unsupported: $*" >&2; exit 99;;
esac
"#, calls=f._root.path().join("gh-calls").display(), created=created.display(), answer=f.answer.display(), denied=denied.display(), historical=historical.display(), body=f._root.path().join("pr-body").display())).unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    if discarded {
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .run_private_vcs_operation("pr.close", json!({"pr":"17", "workspace_path":f.repo, "comment":"Discarded before the fresh delivery."}))
            .unwrap();
        assert_eq!(
            orbit_core::test_support::EngineHost::new(&f.runtime)
                .run_private_vcs_operation("pr.status", json!({"pr":"17", "workspace_path":f.repo}))
                .unwrap()["pull_request"]["state"],
            "CLOSED"
        );
    }

    // Replace the fixture's illustrative historical run with one whose host
    // actions actually produce every candidate/publication checkpoint.
    let mut run = orbit_core::test_support::EngineHost::new(&f
        .runtime)
        .insert_job_run(
            "task_pr_pipeline",
            1,
            Utc::now(),
            Some(json!({"task_ids":[f.task],"completion":if successful {"review"} else {"done"},"auto_fix":auto_fix})),
            None,
        )
        .unwrap();
    run.state = JobRunState::Running;
    run.pid = Some(std::process::id());
    run.started_at = Some(Utc::now());
    save_run(f, &run);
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
        json!({"job_run_id":run.run_id,"run_id":run.run_id,"task_ids":[f.task],"base":"main","base_sync":"remote"}),
    );
    checkpoint(f, &run.run_id, 0, "worktree", setup.clone());
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    if discarded {
        let resumed = f.action(
            "candidate_resume",
            json!({"job_run_id":run.run_id,
            "task_ids":[f.task],"workspace_path":checkout,"base_sha":setup["base_sha"],
            "prior_job_run_id":setup["prior_job_run_id"]}),
        );
        assert_eq!(resumed["outcome"], "fresh");
        assert_eq!(resumed["implement"], true);
        assert!(resumed["prior_pull_request"].is_null());
        checkpoint(f, &run.run_id, 6, "resume_candidate", resumed);
    }
    std::fs::write(
        checkout.join("source.txt"),
        format!("complete published candidate {number}\n"),
    )
    .unwrap();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                execution_summary: Some(
                    concat!(
                        "Outcome: success\n",
                        "Changes: complete the source repair and preserve its public behavior.\n",
                        "Assessment: candidate ready for host validation.",
                    )
                    .into(),
                ),
                ..Default::default()
            },
        )
        .unwrap();
    let commit = f.action("git_commit", json!({"job_run_id":run.run_id,"scope":"all","workspace_path":checkout,"base_sha":setup["base_sha"],"base_ref":setup["base_ref"]}));
    checkpoint(f, &run.run_id, 1, "commit", commit);
    if validated {
        // Reproduce routine preparation against a base that advanced after setup.
        git(&f.repo, &["checkout", "main"]);
        std::fs::write(
            f.repo.join("preparation-base.txt"),
            "advance before publication\n",
        )
        .unwrap();
        git(&f.repo, &["add", "preparation-base.txt"]);
        git(&f.repo, &["commit", "-qm", "advance before preparation"]);
        git(&f.repo, &["push", "origin", "main"]);
        f.base = git(&f.repo, &["rev-parse", "HEAD"]);
    }
    let prepared = f.action("pr_prepare", json!({"job_run_id":run.run_id,"workspace_path":checkout,"completed_task_ids":[f.task],"base":"main","base_sync":"remote","authenticate_preparation":validated}));
    checkpoint(f, &run.run_id, 2, "prepare_branch", prepared.clone());
    let mut sync_input = prepared.clone();
    sync_input["job_run_id"] = json!(run.run_id);
    sync_input["step_id"] = json!("sync_base");
    sync_input["workspace_path"] = json!(checkout);
    sync_input["completed_task_ids"] = json!([f.task]);
    sync_input["preparation"] = prepared;
    let sync = f.action("git_rebase", sync_input);
    checkpoint(f, &run.run_id, 3, "sync_base", sync);
    f.branch = git(&checkout, &["branch", "--show-current"]);
    f.head = git(&checkout, &["rev-parse", "HEAD"]);
    if validated || successful {
        let validation = f.action("candidate_validate", json!({"job_run_id":run.run_id,"completed_task_ids":[f.task],"workspace_path":checkout,"base_sha":f.base}));
        let expected = if f
            .runtime
            .base()
            .workflow_required_validation_commands()
            .is_empty()
        {
            "skipped_no_required_commands"
        } else {
            "passed"
        };
        assert_eq!(validation["decision"], expected);
        if validated {
            checkpoint(f, &run.run_id, 4, "validate", validation);
            let settled = f.action("review_gate_settle", json!({"admission":{"applies":false}}));
            checkpoint(f, &run.run_id, 5, "review_gate_settle", settled);
        }
    }
    let push = f.action("git_push", json!({"job_run_id":run.run_id,"workspace_path":checkout,"branch":f.branch,"base":"main","base_ref":setup["base_ref"]}));
    checkpoint(f, &run.run_id, if validated { 6 } else { 4 }, "push", push);
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["number"] = json!(number.parse::<u64>().unwrap());
    answer["url"] = json!(format!("https://github.com/{slug}/pull/{number}"));
    answer["headRefName"] = json!(f.branch);
    answer["headRefOid"] = json!(f.head);
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    let opened = f.action("pr_open", json!({"job_run_id":run.run_id,"workspace_path":checkout,"completed_task_ids":[f.task],"head":f.branch,"base":"main","base_ref":setup["base_ref"],"base_sha":f.base}));
    assert_eq!(opened["pr_created"], true);
    // Reflect the body the public create operation actually sent to the forge.
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["body"] = json!(std::fs::read_to_string(f._root.path().join("pr-body")).unwrap());
    std::fs::write(&f.answer, answer.to_string()).unwrap();

    checkpoint(
        f,
        &run.run_id,
        if validated { 7 } else { 5 },
        "pr_open",
        opened,
    );
    if validated {
        checkpoint(f, &run.run_id, 8, "resume_candidate", Value::Null);
        let promoted = f.action("pr_promote", json!({"job_run_id":run.run_id,"completed_task_ids":[f.task],"workspace_path":checkout,"head":f.branch,"base":"main","base_ref":setup["base_ref"],"base_sha":f.base,"pr_number":number,"pr_url":format!("https://github.com/{slug}/pull/{number}")}));
        checkpoint(f, &run.run_id, 9, "promote", promoted);
    }
    if successful {
        // As in the review-mode pipeline, promotion finishes the delivery
        // without asking for a merge or running the done-only completion step.
        f.action("pr_promote", json!({"job_run_id":run.run_id,"completed_task_ids":[f.task],"workspace_path":checkout,"head":f.branch,"base":"main","base_ref":setup["base_ref"],"base_sha":setup["base_sha"],"pr_number":number,"pr_url":format!("https://github.com/{slug}/pull/{number}")}));
        run.state = JobRunState::Success;
        run.pid = None;
        run.finished_at = Some(Utc::now());
        run.duration_ms = Some(
            (run.finished_at.unwrap() - run.started_at.unwrap())
                .num_milliseconds()
                .try_into()
                .unwrap(),
        );
        save_run(f, &run);
        f.source =
            orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &run.run_id).unwrap();
        f.state = orbit_core::app::run::read_run_state(f.runtime.stored(), &run.run_id)
            .unwrap()
            .unwrap();
        return checkout;
    }
    // A completion observation loses connectivity after the actual publication.
    std::fs::write(&denied, "offline").unwrap();
    let failure = orbit_engine::test_support::with_vcs_retry_wait(
        |_| {},
        || {
            execute_deterministic_action(
                &orbit_core::test_support::EngineHost::new(&f.runtime).with_run_id(&run.run_id),
                "pr_complete",
                &json!({}),
            &json!({"job_run_id":run.run_id,"completed_task_ids":[f.task],"workspace_path":checkout,
                "pr_number":number,"completion":"done","auto_fix":auto_fix,"head":f.branch,
                "published_head_sha":f.head,"base":"main","max_wait_seconds":0}),
            false, &HashMap::new(), None).unwrap_err()
        },
    );
    assert!(
        failure.to_string().contains("TLS handshake timeout"),
        "{failure}"
    );
    std::fs::rename(&denied, denied.with_extension("recovered")).unwrap();
    assert_eq!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .run_private_vcs_operation("pr.status", json!({"pr":"17","workspace_path":f.repo}))
            .unwrap()["pull_request"]["headRefOid"],
        json!(f.head),
        "final recovery verifies connectivity and the existing PR"
    );
    f.source =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &run.run_id).unwrap();
    f.state = orbit_core::app::run::read_run_state(f.runtime.stored(), &run.run_id)
        .unwrap()
        .unwrap();
    checkout
}

pub(super) fn requeue(f: &mut Fixture) {
    let observed = task::final_recovery_revision(
        f.runtime.stored(),
        &task::get_task(f.runtime.stored(), &f.task).unwrap(),
    )
    .unwrap();
    let request = FinalRecoveryRequest {
        task_id: f.task.clone(),
        run_id: f.source.run_id.clone(),
        observed,
        repo_root: f.repo.clone(),
        base_ref: "origin/main".into(),
        completion: FinalRecoveryCompletion::Review,
        requeue_bound: Default::default(),
    };
    let output =
        json!({"decision":"requeue","reason":"provider observation connectivity recovered"});
    let barrier = std::sync::Barrier::new(2);
    let runtime = &f.runtime;
    std::thread::scope(|scope| {
        let apply = || {
            barrier.wait();
            task::apply_final_recovery(runtime, &request, Some(&output)).unwrap()
        };
        let first = scope.spawn(apply);
        let second = scope.spawn(apply);
        assert_eq!(first.join().unwrap(), FinalRecoveryOutcome::Requeued);
        assert_eq!(second.join().unwrap(), FinalRecoveryOutcome::Requeued);
    });
    assert_eq!(
        task::apply_final_recovery(&f.runtime, &request, Some(&output)).unwrap(),
        FinalRecoveryOutcome::Requeued,
        "lost reply replays the same durable decision"
    );
    f.source.state = JobRunState::Failed;
    f.source.pid = None;
    f.source.finished_at = Some(Utc::now());
    save_run(f, &f.source);
    f.state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    assert!(f.state.failure_activity_checkpoint.is_none());
}

pub(super) fn next(f: &Fixture) -> (JobRun, Value) {
    next_with(f, json!({"task_ids":[f.task]}))
}

pub(super) fn next_with(f: &Fixture, input: Value) -> (JobRun, Value) {
    let mut run = orbit_core::test_support::EngineHost::new(&f.runtime)
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), Some(input), None)
        .unwrap();
    run.state = JobRunState::Running;
    run.pid = Some(std::process::id());
    run.started_at = Some(Utc::now());
    save_run(f, &run);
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
    let setup = f.action(
        "worktree_setup",
        json!({"job_run_id":run.run_id,"run_id":run.run_id,"task_ids":[f.task],"base":"main","base_sync":"remote"}),
    );
    checkpoint(f, &run.run_id, 0, "worktree", setup.clone());
    (run, setup)
}

pub(super) fn rework_request(f: &Fixture) -> Value {
    let inspection = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.request("inspect"),
    )
    .unwrap();
    let mut request = f.submit(inspection["binding"].clone());
    request["source_repair"]["policy_digest"] = inspection["policy_digest"].clone();
    request["source_repair"]["diagnosis"] = json!(
        "Reduce fixture work under the current bounded source specification; preserve this PR."
    );
    request["source_repair"]["unmet_acceptance"] = json!(
        "Published head's complete hosted Check took 1473 seconds (run 42, job 7), exceeding its 900-second acceptance. The existing green correctness result does not meet that criterion."
    );
    request
}

fn successful_publication_requires_fresh_same_pr_implementation() {
    let mut f = Fixture::with_policy("before-landing");
    let original_checkout = publication_inner(&mut f, false, false, true);
    let original = serde_json::to_value(&f.source).unwrap();
    let original_log_path = format!("validation/{}/0.json", f.source.run_id);
    let original_validation =
        task::get_task_artifact(f.runtime.stored(), &f.task, &original_log_path)
            .unwrap()
            .unwrap()
            .content;
    assert_eq!(
        serde_json::from_slice::<Value>(&original_validation).unwrap()["exit_code"],
        0
    );
    let original_head = f.head.clone();
    let original_branch = f.branch.clone();
    // A current specification is necessary input, but does not itself admit
    // another worker. Only the explicit operator request below grants that.
    task::update_task_with_identity(&f.runtime, &f.task,
        orbit_core::app::task::TaskUpdateParams {
            description: Some("Bounded current specification: reduce redundant fixture work while preserving critical behavioral coverage.".into()),
            ..Default::default()
        }, None, Some("codex".into())).unwrap();
    assert!(
        orbit_core::app::run::submit_resume_run(
            &f.runtime,
            &f.source.run_id,
            Some("operator"),
            None
        )
        .is_err()
    );
    assert!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .owner_published_candidate(&f.task, Some(&f.source.run_id))
            .is_err(),
        "automatic reuse cannot authorize rework of a successful publication"
    );
    let request = rework_request(&f);
    let mut implicit = request.clone();
    implicit["source_repair"]
        .as_object_mut()
        .unwrap()
        .remove("unmet_acceptance");
    assert!(
        orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            implicit
        )
        .is_err()
    );

    let barrier = std::sync::Barrier::new(2);
    let (first, second) = std::thread::scope(|scope| {
        let submit = || {
            barrier.wait();
            orbit_core::adapter::tool_execution::run_tool_as_human(
                &f.runtime,
                "orbit.workflow.run.resume",
                request.clone(),
            )
            .unwrap()
        };
        let a = scope.spawn(submit);
        let b = scope.spawn(submit);
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_eq!(
        first["run_id"], second["run_id"],
        "concurrent identical requests admit one continuation"
    );
    let id = first["run_id"].as_str().unwrap();
    f.wait(id);
    let run = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), id).unwrap();
    let input = run.input.as_ref().unwrap();
    assert_eq!(input["completion"], "review");
    assert_eq!(input["auto_fix"], false);
    assert_eq!(input["review"]["timing"], "before-landing");
    assert_eq!(
        input["review"]["required_validation_commands"],
        json!(["true"])
    );
    assert!(
        input["__source_repair"]["diagnosis"]
            .as_str()
            .unwrap()
            .contains("1473")
    );
    assert!(
        orbit_core::app::run::read_run_state(f.runtime.stored(), id)
            .unwrap()
            .unwrap()
            .step_states
            .is_empty(),
        "successful source gates and checkpoints are never inherited"
    );

    for field in ["request_key", "unmet_acceptance", "policy_digest"] {
        let mut divergent = request.clone();
        divergent["source_repair"][field] = json!("divergent");
        assert!(
            orbit_core::adapter::tool_execution::run_tool_as_human(
                &f.runtime,
                "orbit.workflow.run.resume",
                divergent
            )
            .is_err(),
            "{field} cannot duplicate or change a durable authorization"
        );
    }
    let repaired = super::generations::publish_and_stop(&f, id, 1, false);
    assert_ne!(
        repaired, original_head,
        "implementation produces a fresh candidate"
    );
    let adopted = orbit_core::app::run::read_run_state(f.runtime.stored(), id)
        .unwrap()
        .unwrap()
        .pipeline["resume_candidate"]
        .clone();
    assert_eq!(adopted["implement"], true);
    assert_eq!(adopted["reused_branch"], original_branch);
    assert_eq!(adopted["prior_pull_request"], "17");
    let artifact = task::get_task_artifact(
        f.runtime.stored(),
        &f.task,
        &format!("validation/{id}/0.json"),
    )
    .unwrap()
    .unwrap();
    let validation: Value = serde_json::from_slice(&artifact.content).unwrap();
    assert_eq!(validation["tested_head"], repaired);
    assert_eq!(validation["exit_code"], 0);
    assert_eq!(
        validation["run_id"], id,
        "native evidence belongs to the fresh attempt"
    );
    assert_eq!(
        task::get_task_artifact(f.runtime.stored(), &f.task, &original_log_path)
            .unwrap()
            .unwrap()
            .content,
        original_validation,
        "previous green correctness evidence is preserved rather than rewritten as rework acceptance"
    );
    let calls = std::fs::read_to_string(f._root.path().join("gh-calls")).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|line| line.starts_with("pr create "))
            .count(),
        1,
        "the rework reuses the original PR and never creates a replacement"
    );
    let replay = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        request,
    )
    .unwrap();
    assert_eq!(replay["run_id"], id);
    assert_eq!(replay["replayed"], true);
    assert_eq!(
        serde_json::to_value(
            orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &f.source.run_id)
                .unwrap()
        )
        .unwrap(),
        original,
        "the original successful execution and timing observations remain immutable"
    );
    assert_eq!(
        git(&original_checkout, &["rev-parse", "HEAD"]),
        original_head
    );
    f.assert_original();

    // A successful repair publication is itself a valid source for a later
    // bounded specification. Its historical admission is provenance, while
    // the new operator decision must bind the current task meaning afresh.
    let mut successful =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), id).unwrap();
    successful.state = JobRunState::Success;
    successful.duration_ms = Some(1);
    save_run(&f, &successful);
    f.source = successful;
    f.head = repaired;
    f.state = orbit_core::app::run::read_run_state(f.runtime.stored(), id)
        .unwrap()
        .unwrap();
    task::update_task_with_identity(&f.runtime, &f.task,
        orbit_core::app::task::TaskUpdateParams {
            description: Some("Second bounded specification after a successful same-PR publication; preserve the original provenance.".into()),
            ..Default::default()
        }, None, Some("codex".into())).unwrap();
    let mut next_request = rework_request(&f);
    next_request["source_repair"]["request_key"] = json!("successful-generation-2");
    let next = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        next_request,
    )
    .unwrap();
    let next_id = next["run_id"].as_str().unwrap();
    f.wait(next_id);
    assert_ne!(next_id, id);
    assert!(
        orbit_core::app::run::read_run_state(f.runtime.stored(), next_id)
            .unwrap()
            .unwrap()
            .step_states
            .is_empty()
    );
    f.assert_original();
}

fn successful_publication_with_no_local_commands_stays_review_only() {
    let mut f = Fixture::with_policy("before-landing");
    let config = f.repo.join(".orbit/config.toml");
    let configured = std::fs::read_to_string(&config).unwrap().replace(
        "required_validation_commands = [\"true\"]",
        "required_validation_commands = []",
    );
    std::fs::write(&config, configured).unwrap();
    f.runtime = orbit_core::runtime::with_automation_execution_location(
        orbit_core::composition::from_roots(&f._root.path().join("global"), &f.repo.join(".orbit"))
            .unwrap(),
        Some(orbit_types::task::ExecutionLocation {
            machine_id: "hm_fixture".into(),
            machine_name: None,
        }),
    );
    assert!(
        f.runtime
            .base()
            .workflow_required_validation_commands()
            .is_empty()
    );
    let original_checkout = publication_inner(&mut f, false, false, true);
    let original_run = serde_json::to_value(&f.source).unwrap();
    let original_state = serde_json::to_value(&f.state).unwrap();
    let original_head = f.head.clone();
    let request = rework_request(&f);
    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        request.clone(),
    )
    .expect("an explicitly empty local-command policy must admit review-only source repair");
    let id = admitted["run_id"].as_str().unwrap();
    f.wait(id);
    let run = orbit_core::app::run::show_job_run_observed(f.runtime.stored(), id).unwrap();
    let input = run.input.as_ref().unwrap();
    assert_eq!(input["completion"], "review");
    assert_eq!(input["auto_fix"], false);
    assert_eq!(input["review"]["required_validation_commands"], json!([]));
    assert_eq!(input["review"]["timing"], "before-landing");
    assert_eq!(input["__source_repair"]["review"], input["review"]);
    assert!(
        orbit_core::app::run::read_run_state(f.runtime.stored(), id)
            .unwrap()
            .unwrap()
            .step_states
            .is_empty(),
        "source validation and review receipts cannot be inherited"
    );
    let repaired = super::generations::publish_and_stop(&f, id, 1, false);
    assert_ne!(repaired, original_head);
    let state = orbit_core::app::run::read_run_state(f.runtime.stored(), id)
        .unwrap()
        .unwrap();
    assert_eq!(state.pipeline["resume_candidate"]["implement"], true);
    assert_eq!(
        state.pipeline["resume_candidate"]["prior_pull_request"],
        "17"
    );
    assert_eq!(
        state.pipeline["resume_candidate"]["reused_branch"],
        f.branch
    );
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );
    assert!(
        task::get_task_artifact(
            f.runtime.stored(),
            &f.task,
            &format!("validation/{id}/0.json")
        )
        .unwrap()
        .is_none(),
        "no local-command evidence is fabricated when policy configures no commands"
    );
    let calls = std::fs::read_to_string(f._root.path().join("gh-calls")).unwrap();
    assert_eq!(
        calls
            .lines()
            .filter(|line| line.starts_with("pr create "))
            .count(),
        1
    );
    assert!(!calls.lines().any(|line| line.starts_with("pr merge ")));
    let replay = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        request,
    )
    .unwrap();
    assert_eq!(replay["run_id"], id);
    assert_eq!(replay["replayed"], true);
    assert_eq!(
        serde_json::to_value(
            orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &f.source.run_id)
                .unwrap()
        )
        .unwrap(),
        original_run,
        "successful source execution is immutable"
    );
    assert_eq!(
        serde_json::to_value(
            orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
                .unwrap()
                .unwrap()
        )
        .unwrap(),
        original_state,
        "source checkpoints remain immutable"
    );
    assert_eq!(
        git(&original_checkout, &["rev-parse", "HEAD"]),
        original_head
    );
    f.assert_original();
}

fn successful_rework_refuses_changed_authority_scope_and_publication() {
    for case in [
        "evidence",
        "missing_evidence",
        "policy",
        "missing_policy",
        "scope",
        "live",
        "foreign",
        "claimed",
        "merged",
        "head",
        "branch",
        "lease",
        "checkpoint",
        "superseded",
        "terminal",
        "source",
    ] {
        let mut f = Fixture::new();
        publication_inner(&mut f, false, false, true);
        let mut request = rework_request(&f);
        match case {
            "evidence" => request["source_repair"]["unmet_acceptance"] = json!("  "),
            "missing_evidence" | "missing_policy" => {
                request["source_repair"].as_object_mut().unwrap().remove(
                    if case == "missing_evidence" {
                        "unmet_acceptance"
                    } else {
                        "policy_digest"
                    },
                );
            }
            "policy" => request["source_repair"]["policy_digest"] = json!("obsolete"),
            "source" => request["source_repair"]["binding"]["source_digest"] = json!("forged"),
            "scope" => {
                task::update_task_with_identity(
                    &f.runtime,
                    &f.task,
                    orbit_core::app::task::TaskUpdateParams {
                        description: Some("unapproved change since inspection".into()),
                        ..Default::default()
                    },
                    None,
                    Some("codex".into()),
                )
                .unwrap();
            }
            "live" => {
                f.source.pid = Some(std::process::id());
                save_run(&f, &f.source);
            }
            "foreign" => {
                f.runtime
                    .stored()
                    .sqlite_store()
                    .unwrap()
                    .with_transaction(|tx| {
                        tx.connection()
                            .execute(
                                "UPDATE job_runs SET executed_on_json = ?1 WHERE run_id = ?2",
                                [
                                    json!({"machine_id":"hm_foreign","machine_name":null})
                                        .to_string(),
                                    f.source.run_id.clone(),
                                ],
                            )
                            .unwrap();
                        Ok(())
                    })
                    .unwrap();
            }
            "claimed" => {
                f.source.input.as_mut().unwrap()["claimed"] = json!(true);
                save_run(&f, &f.source);
            }
            "merged" | "head" | "branch" => {
                let mut answer: Value =
                    serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
                match case {
                    "merged" => {
                        answer["state"] = json!("MERGED");
                        answer["mergeCommit"] = json!({"oid":f.head});
                    }
                    "head" => answer["headRefOid"] = json!(f.base),
                    "branch" => answer["headRefName"] = json!("foreign"),
                    _ => unreachable!(),
                }
                std::fs::write(&f.answer, answer.to_string()).unwrap();
            }
            "lease" => {
                git(
                    &f.repo,
                    &[
                        "push",
                        "--force",
                        "origin",
                        &format!("main:refs/heads/{}", f.branch),
                    ],
                );
            }
            "checkpoint" => {
                f.state.pipeline["push"]["local_sha"] = json!(f.base);
                orbit_core::app::run::write_run_state(
                    f.runtime.stored(),
                    &f.source.run_id,
                    &f.state,
                )
                .unwrap();
            }
            "superseded" => {
                let mut newer = orbit_core::test_support::EngineHost::new(&f.runtime)
                    .insert_job_run(
                        "task_pr_pipeline",
                        2,
                        Utc::now(),
                        Some(json!({"task_ids":[f.task]})),
                        None,
                    )
                    .unwrap();
                newer.state = JobRunState::Cancelled;
                newer.finished_at = Some(Utc::now());
                save_run(&f, &newer);
                orbit_core::test_support::EngineHost::new(&f.runtime)
                    .apply_task_automation_update(
                        &f.task,
                        TaskAutomationUpdate {
                            job_run_id: Some(newer.run_id),
                            ..Default::default()
                        },
                    )
                    .unwrap();
            }
            "terminal" => {
                orbit_core::test_support::EngineHost::new(&f.runtime)
                    .apply_task_automation_update(
                        &f.task,
                        TaskAutomationUpdate {
                            status: Some(TaskStatus::Done),
                            ..Default::default()
                        },
                    )
                    .unwrap();
            }
            _ => unreachable!(),
        }
        let error = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            request,
        )
        .unwrap_err();
        assert!(error.to_string().contains("refused"), "{case}: {error}");
        assert!(
            !task::get_task_history(f.runtime.stored(), &f.task)
                .unwrap()
                .iter()
                .any(|e| e.event == "source_repair_reserved"),
            "{case} must refuse before reserving another worker"
        );
    }
}

fn successful_rework_reconciles_unknown_spawn_reply() {
    let mut f = Fixture::new();
    publication_inner(&mut f, false, false, true);
    let request = rework_request(&f);
    orbit_core::test_support::install_substitute_pipeline_worker([f
        ._root
        .path()
        .join("missing-worker")
        .to_string_lossy()
        .into_owned()]);
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        request.clone(),
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("spawn pipeline worker"),
        "{error}"
    );
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let first = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        request.clone(),
    )
    .unwrap();
    let second = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        request,
    )
    .unwrap();
    assert_eq!(first["run_id"], second["run_id"]);
    assert_eq!(first["replayed"], true);
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .iter()
            .filter(|e| e.event == "source_repair_reserved")
            .count(),
        1
    );
    f.assert_original();
}

fn successful_rework_binds_current_policy_before_submission_and_source_effects() {
    let mut f = Fixture::with_policy("before-landing");
    publication_inner(&mut f, false, false, true);
    let old_request = rework_request(&f);
    let config = f.repo.join(".orbit/config.toml");
    let changed = std::fs::read_to_string(&config).unwrap().replace(
        "before_landing = true",
        "before_landing = false\nbefore_pr = true",
    );
    std::fs::write(&config, changed).unwrap();
    let reload = |f: &mut Fixture| {
        f.runtime = orbit_core::runtime::with_automation_execution_location(
            orbit_core::composition::from_roots(
                &f._root.path().join("global"),
                &f.repo.join(".orbit"),
            )
            .unwrap(),
            Some(orbit_types::task::ExecutionLocation {
                machine_id: "hm_fixture".into(),
                machine_name: None,
            }),
        );
    };
    reload(&mut f);
    let error = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        old_request,
    )
    .unwrap_err();
    assert!(error.to_string().contains("policy_digest"), "{error}");
    assert!(
        !task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .iter()
            .any(|e| e.event == "source_repair_reserved")
    );
    let request = rework_request(&f);
    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        request,
    )
    .unwrap();
    let id = admitted["run_id"].as_str().unwrap();
    f.wait(id);
    assert_eq!(
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), id)
            .unwrap()
            .input
            .unwrap()["review"]["timing"],
        "before-pr"
    );
    f.start_actions(id);
    let setup = f.action(
        "worktree_setup",
        json!({"job_run_id":id,"task_ids":[f.task],"base":"main","base_sync":"remote"}),
    );
    let changed = std::fs::read_to_string(&config).unwrap().replace(
        "required_validation_commands = [\"true\"]",
        "required_validation_commands = [\"false\"]",
    );
    std::fs::write(&config, changed).unwrap();
    reload(&mut f);
    let error = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&f.runtime),
        "candidate_resume",
        &json!({}),
        &json!({"job_run_id":id,"task_ids":[f.task],"workspace_path":setup["workspace_path"],"base_sha":setup["base_sha"]}),
        false, &HashMap::new(), None).unwrap_err();
    assert!(error.to_string().contains("current policy"), "{error}");
    assert_eq!(
        git(
            PathBuf::from(setup["workspace_path"].as_str().unwrap()).as_path(),
            &["branch", "--show-current"]
        ),
        setup["head_ref"].as_str().unwrap(),
        "policy drift refuses before adopting or modifying the published branch"
    );
    f.assert_original();
}

crate::scenario_table!(
    successful_source_rework_scenarios,
    successful_publication_with_no_local_commands_stays_review_only,
    successful_publication_requires_fresh_same_pr_implementation,
    successful_rework_refuses_changed_authority_scope_and_publication,
    successful_rework_reconciles_unknown_spawn_reply,
    successful_rework_binds_current_policy_before_submission_and_source_effects,
);

pub(super) fn published_completion_requeue_adopts_without_reimplementation() {
    let mut f = Fixture::new();
    let original_checkout = publication(&mut f);
    requeue(&mut f);
    let before = serde_json::to_value(&f.state).unwrap();
    let (run, setup) = next(&f);
    let resumed = f.action("candidate_resume", json!({"job_run_id":run.run_id,"task_ids":[f.task],"workspace_path":setup["workspace_path"],"base_sha":setup["base_sha"]}));
    assert_eq!(resumed["outcome"], "resumed_carried");
    assert_eq!(resumed["implement"], false);
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["prior_pull_request"], "17");
    let preserved_entries = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .into_iter()
        .filter(|e| e.event == orbit_types::workflow::PUBLISHED_OWNER_REQUEUED_EVENT)
        .collect::<Vec<_>>();
    assert_eq!(preserved_entries.len(), 1);
    let preserved = &preserved_entries[0];
    assert_eq!(preserved.by, "system");
    let Some(orbit_types::task::TaskDecision::PreservedPublication(record)) = &preserved.decision
    else {
        panic!("expected typed PreservedPublication decision, got {preserved:?}");
    };
    assert_eq!(record.schema_version, 1);
    assert_eq!(record.source_run_id, f.source.run_id);
    assert!(!record.failure_handoff);
    assert_eq!(
        orbit_types::workflow::PreservedPublication::from_history_entry(preserved).unwrap(),
        record.clone()
    );
    let note_json: Value = serde_json::from_str(preserved.note.as_deref().unwrap()).unwrap();
    assert_eq!(note_json["schema_version"], 1);
    assert_eq!(note_json["source_run_id"], f.source.run_id);
    assert!(note_json.get("failure_handoff").is_none());
    checkpoint(&f, &run.run_id, 6, "resume_candidate", resumed);
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    assert!(
        git(&original_checkout, &["branch", "--show-current"])
            .starts_with(&format!("{}-superseded-", f.branch)),
        "the old checkout and its head remain intact"
    );
    assert_eq!(git(&original_checkout, &["rev-parse", "HEAD"]), f.head);
    let commit = f.action("git_commit", json!({"job_run_id":run.run_id,"scope":"all","workspace_path":checkout,"base_sha":setup["base_sha"],"base_ref":setup["base_ref"]}));
    assert_eq!(commit["committed"], true);
    let validated = f.action("candidate_validate", json!({"job_run_id":run.run_id,"completed_task_ids":[f.task],"workspace_path":checkout,"base_sha":setup["base_sha"],"base_ref":setup["base_ref"]}));
    assert_eq!(validated["decision"], "passed");
    let pushed = f.action("git_push", json!({"job_run_id":run.run_id,"workspace_path":checkout,"branch":f.branch,"base":"main","base_ref":setup["base_ref"]}));
    assert_eq!(pushed["branch"], f.branch);
    assert_eq!(
        pushed["remote_sha_before"], f.head,
        "publication retains the original branch lease even when the commit is unchanged"
    );
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(git(&checkout, &["rev-parse", "HEAD"]));
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    let opened = f.action("pr_open", json!({"job_run_id":run.run_id,"workspace_path":checkout,"completed_task_ids":[f.task],"head":f.branch,"base":"main","base_ref":setup["base_ref"],"base_sha":setup["base_sha"]}));
    assert_eq!(opened["pr_reused"], true);
    assert_eq!(opened["pr_number"], "17");
    assert_eq!(
        serde_json::to_value(
            orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
                .unwrap()
                .unwrap()
        )
        .unwrap(),
        before,
        "publication/review/execution evidence is immutable"
    );
}

pub(super) fn failed_requeued_publisher_is_inspected_and_submitted_without_a_successor() {
    let mut f = Fixture::new();
    publication(&mut f);
    requeue(&mut f);

    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Backlog);
    assert_eq!(task.job_run_id.as_deref(), Some(f.source.run_id.as_str()));

    let inspection = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.request("inspect"),
    )
    .unwrap();
    let binding = inspection["binding"].clone();
    assert_eq!(binding["source_run_id"], f.source.run_id);
    assert!(binding["superseded"].is_null());
    let still_directly_bound = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(still_directly_bound.status, TaskStatus::Backlog);
    assert_eq!(
        still_directly_bound.job_run_id.as_deref(),
        Some(f.source.run_id.as_str()),
        "inspection must not require or create a successor"
    );

    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.submit(binding),
    )
    .unwrap();
    assert_eq!(admitted["retry_source_run_id"], f.source.run_id);
    assert_ne!(admitted["run_id"], f.source.run_id);
    let run_id = admitted["run_id"].as_str().unwrap();
    f.wait(run_id);
    assert_eq!(
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), run_id)
            .unwrap()
            .retry_source_run_id
            .as_deref(),
        Some(f.source.run_id.as_str())
    );
    assert!(
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .iter()
            .any(|entry| entry.event == "source_repair_reserved")
    );
}

pub(super) fn failed_requeued_direct_publisher_retains_authority_and_drift_refusals() {
    for case in ["live", "foreign", "changed", "unacknowledged"] {
        let mut f = Fixture::new();
        publication(&mut f);

        if case == "unacknowledged" {
            f.source.state = JobRunState::Failed;
            f.source.pid = None;
            f.source.finished_at = Some(Utc::now());
            save_run(&f, &f.source);
            orbit_core::test_support::EngineHost::new(&f.runtime)
                .apply_task_automation_update(
                    &f.task,
                    TaskAutomationUpdate {
                        status: Some(TaskStatus::Backlog),
                        ..Default::default()
                    },
                )
                .unwrap();
        } else {
            requeue(&mut f);
            match case {
                "live" => {
                    f.source.pid = Some(std::process::id());
                    save_run(&f, &f.source);
                }
                "foreign" => {
                    f.runtime
                        .stored()
                        .sqlite_store()
                        .unwrap()
                        .with_transaction(|tx| {
                            tx.connection()
                                .execute(
                                    "UPDATE job_runs SET executed_on_json = ?1 WHERE run_id = ?2",
                                    [
                                        json!({"machine_id":"hm_foreign","machine_name":null})
                                            .to_string(),
                                        f.source.run_id.clone(),
                                    ],
                                )
                                .unwrap();
                            Ok(())
                        })
                        .unwrap();
                }
                "changed" => {}
                _ => unreachable!(),
            }
        }

        if case == "changed" {
            let binding = f.inspect();
            task::update_task_with_identity(
                &f.runtime,
                &f.task,
                orbit_core::app::task::TaskUpdateParams {
                    description: Some("changed after source inspection".into()),
                    ..Default::default()
                },
                None,
                Some("codex".into()),
            )
            .unwrap();
            let refused = orbit_core::adapter::tool_execution::run_tool_as_human(
                &f.runtime,
                "orbit.workflow.run.resume",
                f.submit(binding),
            )
            .unwrap_err();
            assert!(
                refused.to_string().contains("binding is stale"),
                "{refused}"
            );
        } else {
            let refused = orbit_core::adapter::tool_execution::run_tool_as_human(
                &f.runtime,
                "orbit.workflow.run.resume",
                f.request("inspect"),
            )
            .unwrap_err();
            assert!(refused.to_string().contains("refused"), "{case}: {refused}");
        }
        assert!(
            !task::get_task_history(f.runtime.stored(), &f.task)
                .unwrap()
                .iter()
                .any(|entry| entry.event == "source_repair_reserved")
        );
    }
}

pub(super) fn published_requeue_refuses_changed_scope_head_and_incomplete_source() {
    for case in ["scope", "head", "before_commit", "lost_checkpoint"] {
        let mut f = Fixture::new();
        publication(&mut f);
        requeue(&mut f);
        match case {
            "scope" => {
                task::update_task_with_identity(
                    &f.runtime,
                    &f.task,
                    orbit_core::app::task::TaskUpdateParams {
                        description: Some("changed mandate".into()),
                        ..Default::default()
                    },
                    None,
                    Some("codex".into()),
                )
                .unwrap();
            }
            "head" => {
                let mut answer: Value =
                    serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
                answer["headRefOid"] = json!(f.base);
                std::fs::write(&f.answer, answer.to_string()).unwrap();
            }
            "before_commit" => {
                f.state.pipeline.as_object_mut().unwrap().remove("commit");
                f.state.step_states.insert(1, JobRunState::Failed);
                f.state.step_outputs.remove(&1);
                orbit_core::app::run::write_run_state(
                    f.runtime.stored(),
                    &f.source.run_id,
                    &f.state,
                )
                .unwrap();
            }
            "lost_checkpoint" => {
                f.state.step_states.insert(5, JobRunState::Failed);
                orbit_core::app::run::write_run_state(
                    f.runtime.stored(),
                    &f.source.run_id,
                    &f.state,
                )
                .unwrap();
            }
            _ => unreachable!(),
        }
        let (run, setup) = next(&f);
        let error = execute_deterministic_action(
            &orbit_core::test_support::EngineHost::new(&f.runtime),
            "candidate_resume",
            &json!({}),
            &json!({
                "job_run_id":run.run_id,
                "task_ids":[f.task],
                "workspace_path":setup["workspace_path"],
                "base_sha":setup["base_sha"],
                "prior_job_run_id":setup["prior_job_run_id"]
            }),
            false,
            &HashMap::new(),
            None,
        )
        .unwrap_err();
        assert!(error.to_string().contains("refused"), "{case}: {error}");
        assert_eq!(
            git(
                &PathBuf::from(setup["workspace_path"].as_str().unwrap()),
                &["status", "--porcelain"]
            ),
            "",
            "refusal occurs before replacement implementation"
        );
    }
}

pub(super) fn stopped_successor_is_explicitly_bound_when_repairing_older_publication() {
    let mut f = Fixture::new();
    publication(&mut f);
    requeue(&mut f);
    let source_before = serde_json::to_value(
        orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id).unwrap(),
    )
    .unwrap();
    let (mut successor, setup) = next(&f);
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    std::fs::write(checkout.join("retained.txt"), "interrupted newer work\n").unwrap();
    successor.state = JobRunState::Cancelled;
    successor.pid = None;
    successor.finished_at = Some(Utc::now());
    save_run(&f, &successor);
    let binding = f.inspect();
    assert_eq!(binding["superseded"]["run_id"], successor.run_id);
    let input = f.submit(binding);
    let result = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        input.clone(),
    )
    .unwrap();
    let id = result["run_id"].as_str().unwrap();
    f.wait(id);
    let replay = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        input,
    )
    .unwrap();
    assert_eq!(
        replay["run_id"], id,
        "unknown reply cannot admit a second recovery"
    );
    f.start_actions(id);
    let repair_setup = f.action(
        "worktree_setup",
        json!({"job_run_id":id,"run_id":id,"task_ids":[f.task],"base":"main","base_sync":"remote"}),
    );
    let resume_input = json!({"job_run_id":id,"task_ids":[f.task],"workspace_path":repair_setup["workspace_path"],"base_sha":repair_setup["base_sha"]});
    let resumed = f.action("candidate_resume", resume_input.clone());
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    assert_eq!(resumed["prior_pull_request"], "17");
    let successor_state =
        orbit_core::app::run::read_run_state(f.runtime.stored(), &successor.run_id)
            .unwrap()
            .unwrap();
    let mut changed = successor_state.clone();
    changed.step_states.insert(1, JobRunState::Running);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &successor.run_id, &changed).unwrap();
    let refused = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&f.runtime),
        "candidate_resume",
        &json!({}),
        &resume_input,
        false,
        &HashMap::new(),
        None,
    )
    .unwrap_err();
    assert!(
        refused.to_string().contains("candidate/publication action"),
        "an attempt before checkpointing invalidates the inspected binding: {refused}"
    );
    assert_eq!(
        std::fs::read_to_string(checkout.join("retained.txt")).unwrap(),
        "interrupted newer work\n"
    );
    assert_eq!(
        serde_json::to_value(
            orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id).unwrap()
        )
        .unwrap(),
        source_before
    );
}

pub(super) fn legacy_publication_behind_a_stopped_successor_cannot_start_fresh() {
    // A pre-preservation publication has host evidence and a task PR reference,
    // but no new preservation event. A stopped fresh successor must not hide it.
    let f = Fixture::new();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
    let (mut successor, _) = next(&f);
    successor.state = JobRunState::Cancelled;
    successor.pid = None;
    successor.finished_at = Some(Utc::now());
    save_run(&f, &successor);
    let binding = f.inspect();
    assert_eq!(binding["source_run_id"], f.source.run_id);
    assert_eq!(binding["superseded"]["run_id"], successor.run_id);
    let mut unpublished = f.request("inspect");
    unpublished["id"] = json!(successor.run_id);
    assert!(
        orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            unpublished
        )
        .is_err(),
        "a setup-only predecessor cannot be inspected as the publisher"
    );
    let (mut incoming, setup) = next(&f);
    assert_eq!(setup["prior_job_run_id"], successor.run_id);
    let successor_state =
        orbit_core::app::run::read_run_state(f.runtime.stored(), &successor.run_id)
            .unwrap()
            .unwrap();
    assert!(successor_state.pipeline.get("worktree").is_some());
    assert!(successor_state.pipeline.get("push").is_none());
    let error = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&f.runtime),
        "candidate_resume",
        &json!({}),
        &json!({
            "job_run_id":incoming.run_id,
            "task_ids":[f.task],
            "workspace_path":setup["workspace_path"],
            "base_sha":setup["base_sha"],
            "prior_job_run_id":setup["prior_job_run_id"]
        }),
        false,
        &HashMap::new(),
        None,
    )
    .unwrap_err();
    let guidance = error.to_string();
    assert!(
        guidance.contains("explicit source repair"),
        "known legacy publication requires explicit source selection: {error}"
    );
    assert!(
        !guidance.contains(&format!("publishing run '{}'", successor.run_id)),
        "an unpublished predecessor cannot be offered as the publishing source: {guidance}"
    );
    assert!(guidance.contains("--discard-candidate"), "{guidance}");
    assert_eq!(
        git(
            &PathBuf::from(setup["workspace_path"].as_str().unwrap()),
            &["status", "--porcelain"]
        ),
        "",
        "refusal leaves the incoming checkout untouched"
    );

    // Stop the refused incoming attempt before following the preserving route:
    // explicitly select the original publisher, never the setup-only predecessor.
    incoming.state = JobRunState::Cancelled;
    incoming.pid = None;
    incoming.finished_at = Some(Utc::now());
    save_run(&f, &incoming);
    let listed = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.list",
        json!({"job_id":"task_pr_pipeline"}),
    )
    .unwrap();
    let publisher = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|run| run["run_id"] == f.source.run_id)
        .expect("the older publisher remains available for explicit selection");
    let mut request = f.request("inspect");
    request["id"] = publisher["run_id"].clone();
    let inspection = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        request,
    )
    .unwrap();
    assert_eq!(inspection["binding"]["source_run_id"], f.source.run_id);
    assert_eq!(inspection["binding"]["pull_request"], "17");
    assert_eq!(inspection["binding"]["head_sha"], f.head);
    assert_eq!(
        inspection["binding"]["superseded"]["run_id"],
        incoming.run_id
    );
}

/// Commit `content` on the published branch in its retained checkout and push
/// it, as Orbit's auto-fix does, and point the PR at the new head.
pub(super) fn move_published_branch(f: &Fixture, checkout: &Path, content: &str) -> String {
    std::fs::write(checkout.join("auto-fix.txt"), content).unwrap();
    git(checkout, &["add", "auto-fix.txt"]);
    git(checkout, &["commit", "-qm", "repair the failed check"]);
    git(checkout, &["push", "-q", "origin", &f.branch]);
    let moved = git(checkout, &["rev-parse", "HEAD"]);
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(moved);
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    moved
}

/// Record a repaired head published on the PR, as the completion watcher does.
pub(super) fn record_auto_fix_push(f: &Fixture, by: &str, from: &str, to: &str, run_id: &str) {
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![orbit_types::task::TaskHistoryEntry {
                    actor: None,
                    at: Utc::now(),
                    by: by.into(),
                    event: orbit_types::workflow::PR_AUTO_FIX_PUSHED_EVENT.into(),
                    note: Some(
                        json!({"pr_number":"17","from_head_sha":from,"to_head_sha":to,
                            "blocker":"failed_checks","run_id":run_id})
                        .to_string(),
                    ),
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
}

/// A requeue that preserved its publication is admitted past another task's
/// lock on its own file, its gate defers the footprint, and its next run
/// adopts and reuses the existing PR. The lock is taken before any agent that
/// may edit, and only once the other task releases it.
pub(super) fn published_requeue_is_admitted_past_held_locks_and_reuses_its_pr() {
    let mut f = Fixture::drained();
    publication(&mut f);
    requeue(&mut f);
    let holder = task::add_task(
        &f.runtime,
        orbit_core::app::task::TaskAddParams {
            title: "Overlapping work in review".into(),
            description: "Changes the same file".into(),
            acceptance_criteria: vec!["Observable".into()],
            plan: "Fixture".into(),
            context_files: vec!["file:source.txt".into()],
            complexity: orbit_types::task::TaskComplexity::Medium,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let set_status = |id: &str, status| {
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                id,
                TaskAutomationUpdate {
                    status: Some(status),
                    ..Default::default()
                },
            )
            .unwrap();
    };
    set_status(&holder, TaskStatus::Review);

    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(&f.runtime, &[], None, 50, &[])
            .unwrap();
    let entry = readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == f.task)
        .unwrap();
    assert_eq!(
        (&entry["eligible"], &entry["reason"]),
        (&json!(true), &json!("ready")),
        "the held lock does not hold back the published delivery: {entry}"
    );
    assert_eq!(
        entry["published_delivery"]["source_run_id"],
        f.source.run_id
    );
    assert_eq!(entry["published_delivery"]["pull_request"], "17");

    let reserve = |input: Value| {
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .run_deterministic("reserve_locks", &json!({}), &input, Default::default())
            .unwrap()
    };
    let local = reserve(
        json!({"task_ids":[f.task],"ttl_seconds":120,"delivery_job":"task_local_pipeline"}),
    );
    assert_eq!(
        (&local["reserved"], &local["footprint_deferred"]),
        (&json!(false), &json!(false)),
        "another delivery job waits on the lock as before: {local}"
    );
    let gate =
        reserve(json!({"task_ids":[f.task],"ttl_seconds":120,"delivery_job":"task_pr_pipeline"}));
    assert_eq!(gate["reserved"], true, "{gate}");
    assert_eq!(gate["footprint_deferred"], true);
    assert_eq!(gate["reserved_files"], json!([]), "the grant holds no file");
    assert_eq!(gate["deferred_conflicts"][0]["held_by_id"], holder);
    assert_eq!(
        gate,
        json!({
            "reserved": true,
            "reservation_id": gate["reservation_id"],
            "expires_at": gate["expires_at"],
            "reserved_files": [],
            "conflicts": [],
            "waiting_on_deps": [],
            "footprint_deferred": true,
            "deferred_conflicts": [{"file": "file:source.txt", "held_by": "task", "held_by_id": holder}],
            "published_delivery": {"source_run_id": f.source.run_id, "pull_request": "17"},
        }),
        "deferred grants preserve publication metadata and gate defaults"
    );
    let open = orbit_core::test_support::EngineHost::new(&f.runtime)
        .run_deterministic(
            "gate_starvation_defer",
            &json!({}),
            &json!({"task_ids": [f.task], "reservation": gate}),
            Default::default(),
        )
        .unwrap();
    assert_eq!(open, json!({"deferred": false, "reservation": gate}));

    let (run, setup) = next_with(
        &f,
        json!({"task_ids":[f.task],"footprint_deferred":true,"footprint_wait_seconds":0}),
    );
    let resumed = f.action("candidate_resume", json!({"job_run_id":run.run_id,"task_ids":[f.task],"workspace_path":setup["workspace_path"],"base_sha":setup["base_sha"]}));
    assert_eq!(resumed["outcome"], "resumed_carried");
    assert_eq!(resumed["implement"], false);
    assert_eq!(resumed["prior_pull_request"], "17");
    checkpoint(&f, &run.run_id, 6, "resume_candidate", resumed);

    let refused = orbit_core::test_support::EngineHost::new(&f.runtime)
        .acquire_deferred_footprint(&run.run_id, "agent_implement")
        .unwrap_err();
    assert!(
        refused.to_string().contains("footprint_unavailable")
            && refused.to_string().contains(&holder),
        "an agent that may edit waits for the holder, and names it: {refused}"
    );
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .acquire_deferred_footprint(&run.run_id, "final_recovery")
        .expect("a decision-only recovery edits nothing and takes no lock");
    set_status(&holder, TaskStatus::Done);
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .acquire_deferred_footprint(&run.run_id, "agent_implement")
        .expect("the footprint is taken once the holder releases it");
    set_status(&holder, TaskStatus::Backlog);
    let blocked = reserve(json!({"task_ids":[holder],"ttl_seconds":120}));
    assert_eq!(blocked["reserved"], false);
    assert!(
        blocked["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|conflict| conflict["held_by"] == "reservation"),
        "the run's reservation holds the file against another writer: {blocked}"
    );
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .acquire_deferred_footprint(&run.run_id, "agent_review_repair")
        .expect("a run already holding its footprint reserves nothing again");

    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    let commit = f.action("git_commit", json!({"job_run_id":run.run_id,"scope":"all","workspace_path":checkout,"base_sha":setup["base_sha"],"base_ref":setup["base_ref"]}));
    assert_eq!(commit["committed"], true);
    let pushed = f.action("git_push", json!({"job_run_id":run.run_id,"workspace_path":checkout,"branch":f.branch,"base":"main","base_ref":setup["base_ref"]}));
    assert_eq!(pushed["remote_sha_before"], f.head);
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(git(&checkout, &["rev-parse", "HEAD"]));
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    let opened = f.action("pr_open", json!({"job_run_id":run.run_id,"workspace_path":checkout,"completed_task_ids":[f.task],"head":f.branch,"base":"main","base_ref":setup["base_ref"],"base_sha":setup["base_sha"]}));
    assert_eq!(opened["pr_reused"], true);
    assert_eq!(opened["pr_number"], "17");
}

/// An operator's explicit ship of a preserved published delivery overrides
/// the local lock its gate deferred on: the gate keeps the publication, does
/// not defer the footprint to the leaf, and the task's history names the
/// holder. Without the mark the same shipment still defers and waits.
pub(super) fn operator_shipped_published_requeue_overrides_held_local_lock() {
    let mut f = Fixture::drained();
    publication(&mut f);
    requeue(&mut f);
    let holder = task::add_task(
        &f.runtime,
        orbit_core::app::task::TaskAddParams {
            title: "Overlapping work in review".into(),
            description: "Changes the same file".into(),
            acceptance_criteria: vec!["Observable".into()],
            plan: "Fixture".into(),
            context_files: vec!["file:source.txt".into()],
            complexity: orbit_types::task::TaskComplexity::Medium,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &holder,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
        )
        .unwrap();
    let reserve = |input: Value| {
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .run_deterministic("reserve_locks", &json!({}), &input, Default::default())
            .unwrap()
    };
    let overrides = |f: &Fixture| {
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .into_iter()
            .filter(|entry| entry.event == "readiness_overridden")
            .map(|entry| entry.note.unwrap_or_default())
            .collect::<Vec<_>>()
    };

    let unmarked =
        reserve(json!({"task_ids":[f.task],"ttl_seconds":120,"delivery_job":"task_pr_pipeline"}));
    assert_eq!(
        (&unmarked["reserved"], &unmarked["footprint_deferred"]),
        (&json!(true), &json!(true)),
        "an unmarked preserved shipment still defers its footprint: {unmarked}"
    );
    assert!(
        overrides(&f).is_empty(),
        "an unmarked shipment records no override: {:?}",
        overrides(&f)
    );

    let gate = reserve(
        json!({"task_ids":[f.task],"ttl_seconds":120,"delivery_job":"task_pr_pipeline","operator_readiness_override":true}),
    );
    assert_eq!(gate["reserved"], true, "{gate}");
    assert_eq!(
        gate["footprint_deferred"], false,
        "the operator's ship does not defer the footprint to its leaf: {gate}"
    );
    assert_eq!(gate["reserved_files"], json!([]), "{gate}");
    assert_eq!(
        gate["published_delivery"],
        json!({"source_run_id": f.source.run_id, "pull_request": "17"}),
        "the preserved publication is still carried: {gate}"
    );
    let notes = overrides(&f);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].contains(&format!("context_lock_conflict (task {} on ", holder)),
        "the history names the overridden holder: {notes:?}"
    );

    // The gate forwards `footprint_deferred: false` to the leaf, so its first
    // editing activity takes no footprint wait while the holder still holds.
    let (run, setup) = next_with(
        &f,
        json!({"task_ids":[f.task],"footprint_deferred":gate["footprint_deferred"],"footprint_wait_seconds":0}),
    );
    let resumed = f.action("candidate_resume", json!({"job_run_id":run.run_id,"task_ids":[f.task],"workspace_path":setup["workspace_path"],"base_sha":setup["base_sha"]}));
    assert_eq!(resumed["outcome"], "resumed_carried");
    assert_eq!(resumed["prior_pull_request"], "17");
    checkpoint(&f, &run.run_id, 6, "resume_candidate", resumed);
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .acquire_deferred_footprint(&run.run_id, "agent_implement")
        .expect("the editing activity does not wait for the overridden local holder");
}

/// [ORB-24993] A resumed published delivery whose deferred footprint stays
/// busy ends held, and terminal cleanup returns its task to the backlog
/// still bound to that held run. Admission still treats the task as the
/// preserved publication and defers its footprint again, and the next run
/// adopts the same branch and pull request with no operator source repair.
pub(super) fn footprint_held_resume_keeps_the_preserved_publication() {
    let mut f = Fixture::drained();
    publication(&mut f);
    requeue(&mut f);
    super::crew_redraw::write_provider_limit_crew(&f);
    let holder = task::add_task(
        &f.runtime,
        orbit_core::app::task::TaskAddParams {
            title: "Overlapping work in review".into(),
            description: "Changes the same file".into(),
            acceptance_criteria: vec!["Observable".into()],
            plan: "Fixture".into(),
            context_files: vec!["file:source.txt".into()],
            complexity: orbit_types::task::TaskComplexity::Medium,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let set_status = |id: &str, status| {
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                id,
                TaskAutomationUpdate {
                    status: Some(status),
                    ..Default::default()
                },
            )
            .unwrap();
    };
    set_status(&holder, TaskStatus::Review);
    let reserve = |input: Value| {
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .run_deterministic("reserve_locks", &json!({}), &input, Default::default())
            .unwrap()
    };
    let published_delivery = |f: &Fixture| {
        let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
            &f.runtime,
            &[],
            None,
            50,
            &[],
        )
        .unwrap();
        readiness["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["task_id"] == f.task)
            .cloned()
            .unwrap()
    };

    // The first resumed run adopts the publication and commits, then its
    // review repair waits on the holder until the wait runs out.
    set_status(&f.task, TaskStatus::InProgress);
    let (held, setup) = next_with(
        &f,
        json!({"task_ids":[f.task],"footprint_deferred":true,"footprint_wait_seconds":0}),
    );
    let resumed = f.action("candidate_resume", json!({"job_run_id":held.run_id,"task_ids":[f.task],"workspace_path":setup["workspace_path"],"base_sha":setup["base_sha"],"prior_job_run_id":setup["prior_job_run_id"]}));
    assert_eq!(resumed["outcome"], "resumed_carried");
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    checkpoint(&f, &held.run_id, 6, "resume_candidate", resumed);
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    let commit = f.action("git_commit", json!({"job_run_id":held.run_id,"scope":"all","workspace_path":checkout,"base_sha":setup["base_sha"],"base_ref":setup["base_ref"]}));
    assert_eq!(commit["committed"], true);
    checkpoint(&f, &held.run_id, 1, "commit", commit);
    let refused = orbit_core::test_support::EngineHost::new(&f.runtime)
        .acquire_deferred_footprint(&held.run_id, "agent_review_repair")
        .unwrap_err();
    assert!(refused.to_string().contains(&holder), "{refused}");
    // The worker records the typed hold, then the terminal write runs the
    // real task cleanup.
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .complete_job_run_step(
            &held.run_id,
            &orbit_store::contract::JobRunStepParams {
                step_index: 7,
                target_type: orbit_types::workflow::JobTargetType::Activity,
                target_id: "complete_pr".into(),
                state: JobRunState::Held,
                started_at: Utc::now(),
                finished_at: Utc::now(),
                duration_ms: Some(1),
                exit_code: None,
                lock_wait_ms: None,
                agent_response_json: None,
                error_code: Some(orbit_types::workflow::FOOTPRINT_UNAVAILABLE_ERROR_CODE.into()),
                error_message: Some(refused.to_string()),
            },
        )
        .unwrap();
    RunLifecycle::finalize_job_run(
        &orbit_core::test_support::EngineHost::new(&f.runtime),
        &held.run_id,
        JobRunState::Held,
        Utc::now(),
        Some(1),
    )
    .unwrap();
    let mut stopped =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &held.run_id).unwrap();
    assert_eq!(stopped.state, JobRunState::Held);
    stopped.pid = None;
    save_run(&f, &stopped);
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Backlog);
    assert_eq!(
        task.job_run_id.as_deref(),
        Some(held.run_id.as_str()),
        "the requeue leaves the task bound to the held run"
    );

    // The next admission draws a different pool crew after the limit clears.
    super::crew_redraw::assign_system_crew_to(
        &f,
        orbit_types::task::CrewSource::Redraw(orbit_types::task::RedrawReason::Pool),
        None,
        true,
        "sol",
    );

    let entry = published_delivery(&f);
    assert_eq!(
        (&entry["eligible"], &entry["reason"]),
        (&json!(true), &json!("ready")),
        "the held lock still does not hold back the published delivery: {entry}"
    );
    assert_eq!(
        (
            &entry["published_delivery"]["source_run_id"],
            &entry["published_delivery"]["pull_request"]
        ),
        (&json!(f.source.run_id), &json!("17")),
        "the original preserved publication is still the one to resume: {entry}"
    );
    let gate =
        reserve(json!({"task_ids":[f.task],"ttl_seconds":120,"delivery_job":"task_pr_pipeline"}));
    assert_eq!(
        (&gate["reserved"], &gate["footprint_deferred"]),
        (&json!(true), &json!(true)),
        "admission defers the footprint again: {gate}"
    );
    assert_eq!(gate["published_delivery"]["source_run_id"], f.source.run_id);

    // Once the holder releases, the next run adopts the same branch and PR.
    set_status(&holder, TaskStatus::Done);
    let (run, setup) = next(&f);
    assert_eq!(setup["prior_job_run_id"], held.run_id);
    let resumed = f.action("candidate_resume", json!({"job_run_id":run.run_id,"task_ids":[f.task],"workspace_path":setup["workspace_path"],"base_sha":setup["base_sha"],"prior_job_run_id":setup["prior_job_run_id"]}));
    assert_eq!(resumed["outcome"], "resumed_carried", "{resumed}");
    assert_eq!(resumed["implement"], false);
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["prior_pull_request"], "17");
    checkpoint(&f, &run.run_id, 6, "resume_candidate", resumed);
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    let commit = f.action("git_commit", json!({"job_run_id":run.run_id,"scope":"all","workspace_path":checkout,"base_sha":setup["base_sha"],"base_ref":setup["base_ref"]}));
    assert_eq!(commit["committed"], true);
    let pushed = f.action("git_push", json!({"job_run_id":run.run_id,"workspace_path":checkout,"branch":f.branch,"base":"main","base_ref":setup["base_ref"]}));
    assert_eq!(pushed["remote_sha_before"], f.head);
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(git(&checkout, &["rev-parse", "HEAD"]));
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    let opened = f.action("pr_open", json!({"job_run_id":run.run_id,"workspace_path":checkout,"completed_task_ids":[f.task],"head":f.branch,"base":"main","base_ref":setup["base_ref"],"base_sha":setup["base_sha"]}));
    assert_eq!(opened["pr_reused"], true);
    assert_eq!(opened["pr_number"], "17");
}

/// Two resumed runs that deferred the same footprint behind a third task each
/// hold their task `in-progress` and neither holds a file. Once the holder
/// releases, one run takes the footprint and the other is refused by that
/// reservation alone, and takes it when the first releases — neither waits
/// for the other to time out.
pub(super) fn deferred_resumed_runs_behind_one_holder_take_the_footprint_in_turn() {
    let f = Fixture::drained();
    let add = |title: &str| {
        task::add_task(
            &f.runtime,
            orbit_core::app::task::TaskAddParams {
                title: title.into(),
                description: "Changes the same file".into(),
                acceptance_criteria: vec!["Observable".into()],
                plan: "Fixture".into(),
                context_files: vec!["file:source.txt".into()],
                complexity: orbit_types::task::TaskComplexity::Medium,
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    };
    let set_status = |id: &str, status| {
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                id,
                TaskAutomationUpdate {
                    status: Some(status),
                    ..Default::default()
                },
            )
            .unwrap();
    };
    let holder = add("Overlapping work in review");
    let (first, second) = (f.task.clone(), add("Second resumed publication"));
    set_status(&holder, TaskStatus::Review);
    set_status(&first, TaskStatus::InProgress);
    set_status(&second, TaskStatus::InProgress);
    let deferred_run = |task: &str| {
        let mut run = orbit_core::test_support::EngineHost::new(&f.runtime)
            .insert_job_run(
                "task_pr_pipeline",
                1,
                Utc::now(),
                Some(
                    json!({"task_ids":[task],"footprint_deferred":true,"footprint_wait_seconds":0}),
                ),
                None,
            )
            .unwrap();
        run.state = JobRunState::Running;
        run.pid = Some(std::process::id());
        run.started_at = Some(Utc::now());
        save_run(&f, &run);
        run.run_id
    };
    let (first_run, second_run) = (deferred_run(&first), deferred_run(&second));
    let acquire = |run: &str| {
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .acquire_deferred_footprint(run, "agent_implement")
    };

    for run in [&first_run, &second_run] {
        let refused = acquire(run).unwrap_err().to_string();
        assert!(
            refused.contains("footprint_unavailable") && refused.contains(&holder),
            "the holder still holds the footprint: {refused}"
        );
    }
    set_status(&holder, TaskStatus::Done);

    acquire(&first_run).expect("the other waiter holds no file, so it is no holder");
    let refused = acquire(&second_run).unwrap_err().to_string();
    assert!(
        refused.contains("footprint_unavailable") && refused.contains(&first),
        "an in-progress writer that holds the footprint excludes the second run: {refused}"
    );
    // With no status holder left, the writer's reservation alone excludes it.
    set_status(&first, TaskStatus::Backlog);
    let refused = acquire(&second_run).unwrap_err().to_string();
    assert!(
        refused.contains("footprint_unavailable") && refused.contains("reservation-"),
        "the first run's file reservation excludes the second run: {refused}"
    );

    let locks = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.task.locks",
        json!({}),
    )
    .unwrap();
    let reservation = locks["by_reservation"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["owner_run_id"] == first_run.as_str())
        .expect("the first run holds a reservation with files");
    assert_eq!(reservation["files"], json!(["file:source.txt"]));
    let released = orbit_core::adapter::tool_execution::run_tool(
        &f.runtime,
        "orbit.task.locks.release",
        json!({"reservation_id": reservation["reservation_id"], "model": "codex"}),
    )
    .unwrap();
    assert_eq!(released["released"], true);
    acquire(&second_run).expect("the second run takes the footprint once the first releases it");
}

/// Orbit's own auto-fix moved the published branch before the requeue. The
/// head it recorded publishing is adopted; the next run carries it.
pub(super) fn auto_fix_advanced_publication_is_adopted_at_its_recorded_head() {
    let mut f = Fixture::new();
    let original_checkout = publication(&mut f);
    let published = f.head.clone();
    let repaired = move_published_branch(&f, &original_checkout, "repaired check\n");
    record_auto_fix_push(&f, "system", &published, &repaired, &f.source.run_id);
    requeue(&mut f);
    let (run, setup) = next(&f);
    let resumed = f.action("candidate_resume", json!({"job_run_id":run.run_id,"task_ids":[f.task],"workspace_path":setup["workspace_path"],"base_sha":setup["base_sha"]}));
    assert_eq!(resumed["outcome"], "resumed_carried");
    assert_eq!(resumed["reused_head_sha"], repaired);
    checkpoint(&f, &run.run_id, 6, "resume_candidate", resumed);
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(checkout.join("auto-fix.txt")).unwrap(),
        "repaired check\n",
        "the carried candidate includes the recorded repair"
    );
    let commit = f.action("git_commit", json!({"job_run_id":run.run_id,"scope":"all","workspace_path":checkout,"base_sha":setup["base_sha"],"base_ref":setup["base_ref"]}));
    assert_eq!(commit["committed"], true);
    let pushed = f.action("git_push", json!({"job_run_id":run.run_id,"workspace_path":checkout,"branch":f.branch,"base":"main","base_ref":setup["base_ref"]}));
    assert_eq!(
        pushed["remote_sha_before"], repaired,
        "the next push replaces exactly the head auto-fix published"
    );
}

/// A branch move nothing recorded — or that another run or actor recorded —
/// is still refused.
pub(super) fn unrecorded_publication_move_is_refused() {
    let mut f = Fixture::new();
    let original_checkout = publication(&mut f);
    let published = f.head.clone();
    let moved = move_published_branch(&f, &original_checkout, "unrecorded edit\n");
    record_auto_fix_push(&f, "system", &published, &moved, "jrun-elsewhere");
    record_auto_fix_push(&f, "human:someone", &published, &moved, &f.source.run_id);
    requeue(&mut f);
    let (run, setup) = next(&f);
    let refused = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&f.runtime),
        "candidate_resume",
        &json!({}),
        &json!({
            "job_run_id":run.run_id,
            "task_ids":[f.task],
            "workspace_path":setup["workspace_path"],
            "base_sha":setup["base_sha"]
        }),
        false,
        &HashMap::new(),
        None,
    )
    .unwrap_err();
    assert!(
        refused.to_string().contains("moved"),
        "the unauthenticated move is refused: {refused}"
    );
}

/// Run a resume that needs an editor until its footprint wait runs out: it
/// adopts the publication's branch, commits nothing and ends `held` through
/// the real task cleanup. Returns the run and the base it was set up on.
fn hold_resume_before_a_commit(f: &Fixture, holder: &str) -> (String, String) {
    let (run, setup) = next_with(
        f,
        json!({"task_ids":[f.task],"footprint_deferred":true,"footprint_wait_seconds":0}),
    );
    let resumed = f.action(
        "candidate_resume",
        json!({
            "job_run_id": run.run_id,
            "task_ids": [f.task],
            "workspace_path": setup["workspace_path"],
            "base_sha": setup["base_sha"],
            "prior_job_run_id": setup["prior_job_run_id"],
        }),
    );
    assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    assert_eq!(resumed["reused_branch"], f.branch);
    checkpoint(f, &run.run_id, 6, "resume_candidate", resumed);
    let refused = orbit_core::test_support::EngineHost::new(&f.runtime)
        .acquire_deferred_footprint(&run.run_id, "agent_implement")
        .unwrap_err();
    assert!(refused.to_string().contains(holder), "{refused}");
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .complete_job_run_step(
            &run.run_id,
            &orbit_store::contract::JobRunStepParams {
                step_index: 7,
                target_type: orbit_types::workflow::JobTargetType::Activity,
                target_id: "implement_one".into(),
                state: JobRunState::Held,
                started_at: Utc::now(),
                finished_at: Utc::now(),
                duration_ms: Some(1),
                exit_code: None,
                lock_wait_ms: None,
                agent_response_json: None,
                error_code: Some(orbit_types::workflow::FOOTPRINT_UNAVAILABLE_ERROR_CODE.into()),
                error_message: Some(refused.to_string()),
            },
        )
        .unwrap();
    RunLifecycle::finalize_job_run(
        &orbit_core::test_support::EngineHost::new(&f.runtime),
        &run.run_id,
        JobRunState::Held,
        Utc::now(),
        Some(1),
    )
    .unwrap();
    let mut stopped =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &run.run_id).unwrap();
    assert_eq!(stopped.state, JobRunState::Held);
    stopped.pid = None;
    save_run(f, &stopped);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Backlog
    );
    (run.run_id, setup["base_sha"].as_str().unwrap().to_string())
}

/// A resume that needs an editor renames its own branch, still at its base,
/// onto the publication's branch and only then waits for the footprint. When
/// that wait runs out it has committed nothing, and the next run must still
/// adopt the same branch and pull request. Twice in a row, too. Every other
/// move of the branch stays refused [ORB-42769].
pub(super) fn footprint_held_resume_before_a_commit_keeps_the_pull_request() {
    let mut f = Fixture::drained();
    publication(&mut f);
    requeue(&mut f);
    // The base moves under the published change, so resuming it needs an editor.
    git(&f.repo, &["checkout", "main"]);
    std::fs::write(f.repo.join("source.txt"), "conflicting base change\n").unwrap();
    git(&f.repo, &["add", "source.txt"]);
    git(
        &f.repo,
        &["commit", "-qm", "conflict with the published change"],
    );
    git(&f.repo, &["push", "origin", "main"]);
    let holder = task::add_task(
        &f.runtime,
        orbit_core::app::task::TaskAddParams {
            title: "Overlapping work in review".into(),
            description: "Changes the same file".into(),
            acceptance_criteria: vec!["Observable".into()],
            plan: "Fixture".into(),
            context_files: vec!["file:source.txt".into()],
            complexity: orbit_types::task::TaskComplexity::Medium,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
    .id;
    let set_status = |id: &str, status| {
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                id,
                TaskAutomationUpdate {
                    status: Some(status),
                    ..Default::default()
                },
            )
            .unwrap();
    };
    set_status(&holder, TaskStatus::Review);
    let local_ref = format!("refs/heads/{}", f.branch);

    let (first, base) = hold_resume_before_a_commit(&f, &holder);
    assert_eq!(
        git(&f.repo, &["rev-parse", &local_ref]),
        base,
        "the held run left the publication's branch at its own base"
    );
    let (second, _) = hold_resume_before_a_commit(&f, &holder);

    set_status(&holder, TaskStatus::Done);
    let (run, setup) = next_with(
        &f,
        json!({"task_ids":[f.task],"footprint_deferred":true,"footprint_wait_seconds":0}),
    );
    let input = json!({
        "job_run_id": run.run_id,
        "task_ids": [f.task],
        "workspace_path": setup["workspace_path"],
        "base_sha": setup["base_sha"],
        "prior_job_run_id": setup["prior_job_run_id"],
    });
    let held_tip = git(&f.repo, &["rev-parse", &local_ref]);
    let stray = git(
        &f.repo,
        &[
            "commit-tree",
            &format!("{held_tip}^{{tree}}"),
            "-p",
            &held_tip,
            "-m",
            "unrecorded work",
        ],
    );

    // A local tip no held run recorded as its base.
    git(&f.repo, &["update-ref", &local_ref, &stray]);
    let error = f.action_error("candidate_resume", input.clone());
    assert!(error.contains("retained local branch moved"), "{error}");
    git(&f.repo, &["update-ref", &local_ref, &held_tip]);

    // Held runs that recorded a commit of their own, which is not this tip.
    let read_state = |id: &str| {
        orbit_core::app::run::read_run_state(f.runtime.stored(), id)
            .unwrap()
            .unwrap()
    };
    let write_state = |id: &str, state: &PipelineState| {
        orbit_core::app::run::write_run_state(f.runtime.stored(), id, state).unwrap()
    };
    let recorded = [&first, &second].map(|id| (id, read_state(id)));
    for (id, state) in &recorded {
        let mut committed = state.clone();
        committed.record_pipeline_output("commit", json!({"commit_sha": stray}));
        write_state(id, &committed);
    }
    let error = f.action_error("candidate_resume", input.clone());
    assert!(error.contains("retained local branch moved"), "{error}");
    for (id, state) in &recorded {
        write_state(id, state);
    }

    // A published branch that no longer names the published head.
    git(
        &f.repo,
        &["push", "-qf", "origin", &format!("{stray}:{local_ref}")],
    );
    let error = f.action_error("candidate_resume", input.clone());
    assert!(error.contains("source repair refused"), "{error}");
    git(
        &f.repo,
        &["push", "-qf", "origin", &format!("{}:{local_ref}", f.head)],
    );

    let resumed = f.action("candidate_resume", input);
    assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["prior_pull_request"], "17");
    checkpoint(&f, &run.run_id, 6, "resume_candidate", resumed);
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .acquire_deferred_footprint(&run.run_id, "agent_implement")
        .expect("the footprint is free");
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    std::fs::write(
        checkout.join("source.txt"),
        "conflicting base change\ncomplete published candidate 17\n",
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
    assert_eq!(commit["committed"], true);
    let pushed = f.action(
        "git_push",
        json!({
            "job_run_id": run.run_id,
            "workspace_path": checkout,
            "branch": f.branch,
            "base": "main",
            "base_ref": setup["base_ref"],
        }),
    );
    assert_eq!(pushed["remote_sha_before"], f.head);
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(git(&checkout, &["rev-parse", "HEAD"]));
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    let opened = f.action(
        "pr_open",
        json!({
            "job_run_id": run.run_id,
            "workspace_path": checkout,
            "completed_task_ids": [f.task],
            "head": f.branch,
            "base": "main",
            "base_ref": setup["base_ref"],
            "base_sha": setup["base_sha"],
        }),
    );
    assert_eq!(opened["pr_reused"], true);
    assert_eq!(opened["pr_number"], "17");
}

/// A refused source repair holds its run, and nothing resumes it. A task the
/// run left `in-progress` is blocked under the refusal so that it is seen; a
/// task already in another status keeps it [ORB-42769]. That block waits for
/// the operator, so the recovery backstop does not own it as it owns the block
/// of an ordinary failed run [ORB-43161].
pub(super) fn source_repair_hold_blocks_only_an_in_progress_task() {
    let refusal = orbit_types::workflow::DeliveryRefusal::SourceRepairDecision.error_code();
    for (before, ends, code, after, recoverable) in [
        (
            TaskStatus::InProgress,
            JobRunState::Held,
            refusal,
            TaskStatus::Blocked,
            false,
        ),
        (
            TaskStatus::Backlog,
            JobRunState::Held,
            refusal,
            TaskStatus::Backlog,
            false,
        ),
        (
            TaskStatus::InProgress,
            JobRunState::Failed,
            "STEP_FAILED",
            TaskStatus::Blocked,
            true,
        ),
    ] {
        let mut f = Fixture::drained();
        publication(&mut f);
        requeue(&mut f);
        let (run, _) = next(&f);
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(before),
                    ..Default::default()
                },
            )
            .unwrap();
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .complete_job_run_step(
                &run.run_id,
                &orbit_store::contract::JobRunStepParams {
                    step_index: 6,
                    target_type: orbit_types::workflow::JobTargetType::Activity,
                    target_id: "resume_candidate".into(),
                    state: ends,
                    started_at: Utc::now(),
                    finished_at: Utc::now(),
                    duration_ms: Some(1),
                    exit_code: None,
                    lock_wait_ms: None,
                    agent_response_json: None,
                    error_code: Some(code.into()),
                    error_message: Some("retained local branch moved".into()),
                },
            )
            .unwrap();
        RunLifecycle::finalize_job_run(
            &orbit_core::test_support::EngineHost::new(&f.runtime),
            &run.run_id,
            ends,
            Utc::now(),
            Some(1),
        )
        .unwrap();
        assert_eq!(
            orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &run.run_id)
                .unwrap()
                .state,
            ends
        );
        assert_eq!(
            task::get_task(f.runtime.stored(), &f.task).unwrap().status,
            after,
            "from {before:?}"
        );
        let noted = task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .iter()
            .any(|entry| {
                entry.note.as_deref().is_some_and(|note| {
                    note.contains(&run.run_id) && note.contains("retained local branch moved")
                })
            });
        assert_eq!(noted, after == TaskStatus::Blocked, "from {before:?}");
        let episode = task::blocked_recovery_view(f.runtime.stored(), Utc::now())
            .unwrap()
            .into_iter()
            .find(|view| view.episode.task_id == f.task);
        assert_eq!(
            episode.map(|view| view.disposition),
            recoverable.then_some(task::EpisodeDisposition::Eligible),
            "from {before:?} with {code}"
        );
    }
}

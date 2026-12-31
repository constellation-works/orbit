//! Public lifecycle regression: publication, observation failure, requeue, adoption.

use orbit_core::adapter::tool_execution::{run_tool, run_tool_as_human};
use orbit_core::app::run::{
    read_run_state, show_job_run_observed, submit_resume_run, write_run_state,
};
use orbit_core::app::task::{
    self, FinalRecoveryCompletion, FinalRecoveryOutcome, FinalRecoveryRequest,
};
use orbit_core::test_support::{EngineHost, install_substitute_pipeline_worker};
use orbit_core::unit::workspace_auto::workspace_auto_readiness;
use orbit_engine::{Dispatch, HostEnvironment, ReviewGate, RunLifecycle};
use orbit_types::task::{
    CrewSource, ExecutionLocation, RedrawReason, Task, TaskComplexity, TaskDecision,
    TaskHistoryEntry,
};
use orbit_types::workflow::{
    DeliveryRefusal, FOOTPRINT_UNAVAILABLE_ERROR_CODE, JobRun, JobTargetType,
    PR_AUTO_FIX_PUSHED_EVENT, PUBLISHED_OWNER_REQUEUED_EVENT, PipelineState, PreservedPublication,
};
use std::path::Path;
use std::time::{Duration, Instant};

use super::*;

pub(super) fn host(f: &Fixture) -> EngineHost<'_> {
    EngineHost::new(&f.runtime)
}

fn resume_tool(f: &Fixture, input: Value) -> Result<Value, orbit_common::OrbitError> {
    run_tool_as_human(&f.runtime, "orbit.workflow.run.resume", input)
}

fn resume_ok(f: &Fixture, input: Value) -> Value {
    resume_tool(f, input).unwrap()
}

fn resume_err_contains(f: &Fixture, input: Value, expected: &str, ctx: &str) {
    let error = resume_tool(f, input).unwrap_err();
    assert!(error.to_string().contains(expected), "{ctx}: {error}");
}

fn run_id_of(v: &Value) -> String {
    v["run_id"].as_str().unwrap().into()
}

fn show_run(f: &Fixture, id: &str) -> JobRun {
    show_job_run_observed(f.runtime.stored(), id).unwrap()
}

fn read_state(f: &Fixture, id: &str) -> PipelineState {
    read_run_state(f.runtime.stored(), id).unwrap().unwrap()
}

fn write_state(f: &Fixture, id: &str, state: &PipelineState) {
    write_run_state(f.runtime.stored(), id, state).unwrap();
}

pub(super) fn get_task(f: &Fixture, id: &str) -> Task {
    task::get_task(f.runtime.stored(), id).unwrap()
}

fn task_history(f: &Fixture, id: &str) -> Vec<TaskHistoryEntry> {
    task::get_task_history(f.runtime.stored(), id).unwrap()
}

fn artifact(f: &Fixture, path: &str) -> Option<Vec<u8>> {
    task::get_task_artifact(f.runtime.stored(), &f.task, path)
        .unwrap()
        .map(|a| a.content)
}

fn has_reservation(f: &Fixture) -> bool {
    task_history(f, &f.task)
        .iter()
        .any(|e| e.event == "source_repair_reserved")
}

fn update_task(f: &Fixture, id: &str, update: TaskAutomationUpdate) {
    host(f).apply_task_automation_update(id, update).unwrap();
}

pub(super) fn set_status(f: &Fixture, id: &str, status: TaskStatus) {
    let update = TaskAutomationUpdate {
        status: Some(status),
        ..Default::default()
    };
    update_task(f, id, update);
}

fn update_description(f: &Fixture, description: &str) {
    let p = task::TaskUpdateParams {
        description: Some(description.into()),
        ..Default::default()
    };
    task::update_task_with_identity(&f.runtime, &f.task, p, None, Some("codex".into())).unwrap();
}

fn edit_answer(f: &Fixture, edit: impl FnOnce(&mut Value)) {
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    edit(&mut answer);
    std::fs::write(&f.answer, answer.to_string()).unwrap();
}

fn checkout_path(setup: &Value) -> PathBuf {
    PathBuf::from(setup["workspace_path"].as_str().unwrap())
}

fn git_head(repo: &Path) -> String {
    git(repo, &["rev-parse", "HEAD"])
}

fn push_base_change(f: &Fixture, file: &str, content: &str, msg: &str) {
    git(&f.repo, &["checkout", "main"]);
    std::fs::write(f.repo.join(file), content).unwrap();
    git(&f.repo, &["add", file]);
    git(&f.repo, &["commit", "-qm", msg]);
    git(&f.repo, &["push", "origin", "main"]);
}

fn worktree_setup(f: &Fixture, run_id: &str) -> Value {
    let input = json!({
        "job_run_id": run_id, "run_id": run_id,
        "task_ids": [f.task], "base": "main", "base_sync": "remote",
    });
    f.action("worktree_setup", input)
}

fn resume_input(f: &Fixture, run_id: &str, setup: &Value, with_prior: bool) -> Value {
    let mut input = json!({
        "job_run_id": run_id, "task_ids": [f.task],
        "workspace_path": setup["workspace_path"], "base_sha": setup["base_sha"],
    });
    if with_prior {
        input["prior_job_run_id"] = setup["prior_job_run_id"].clone();
    }
    input
}

pub(super) fn adopt(
    f: &Fixture,
    run_id: &str,
    setup: &Value,
    prior: bool,
    outcome: &str,
    carried: bool,
) {
    let resumed = f.action("candidate_resume", resume_input(f, run_id, setup, prior));
    assert_eq!(resumed["outcome"], outcome, "{resumed}");
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["prior_pull_request"], "17");
    if carried {
        assert_eq!(resumed["implement"], false);
    }
    checkpoint(f, run_id, 6, "resume_candidate", resumed);
}

fn commit_step(f: &Fixture, run_id: &str, setup: &Value) -> Value {
    let checkout = checkout_path(setup);
    let input = json!({
        "job_run_id": run_id, "scope": "all", "workspace_path": checkout,
        "base_sha": setup["base_sha"], "base_ref": setup["base_ref"],
    });
    f.action("git_commit", input)
}

fn push_step(f: &Fixture, run_id: &str, setup: &Value) -> Value {
    let checkout = checkout_path(setup);
    let input = json!({
        "job_run_id": run_id, "workspace_path": checkout,
        "branch": f.branch, "base": "main", "base_ref": setup["base_ref"],
    });
    f.action("git_push", input)
}

fn pr_open_step(f: &Fixture, run_id: &str, setup: &Value, base_sha: &Value) -> Value {
    let checkout = checkout_path(setup);
    let input = json!({
        "job_run_id": run_id, "workspace_path": checkout, "completed_task_ids": [f.task],
        "head": f.branch, "base": "main", "base_ref": setup["base_ref"], "base_sha": base_sha,
    });
    f.action("pr_open", input)
}

pub(super) fn assert_readiness_ready(f: &Fixture) {
    let r = workspace_auto_readiness(&f.runtime, &[], None, 50, &[]).unwrap();
    let e = r["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["task_id"] == f.task)
        .unwrap();
    assert_eq!(
        (&e["eligible"], &e["reason"]),
        (&json!(true), &json!("ready")),
        "{e}"
    );
    assert_eq!(e["published_delivery"]["source_run_id"], f.source.run_id);
    assert_eq!(e["published_delivery"]["pull_request"], "17");
}

fn reserve_locks(f: &Fixture, input: Value) -> Value {
    host(f)
        .run_deterministic("reserve_locks", &json!({}), &input, Default::default())
        .unwrap()
}

fn assert_gate_deferred(g: &Value, deferred: bool, msg: &str) {
    let got = (&g["reserved"], &g["footprint_deferred"]);
    assert_eq!(got, (&json!(true), &json!(deferred)), "{msg}: {g}");
}

fn reserve_pr_gate(f: &Fixture, override_readiness: bool) -> Value {
    let mut input =
        json!({"task_ids":[f.task],"ttl_seconds":120,"delivery_job":"task_pr_pipeline"});
    if override_readiness {
        input["operator_readiness_override"] = json!(true);
    }
    reserve_locks(f, input)
}

fn assert_footprint_refused(f: &Fixture, run: &str, act: &str, needle: &str, msg: &str) {
    let err = host(f)
        .acquire_deferred_footprint(run, act)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("footprint_unavailable") && err.contains(needle),
        "{msg}: {err}"
    );
}

fn stop_run(f: &Fixture, run: &mut JobRun, state: JobRunState) {
    run.state = state;
    run.pid = None;
    run.finished_at = Some(Utc::now());
    save_run(f, run);
}

fn run_twice_concurrently<T: Send>(op: impl Fn() -> T + Sync) -> (T, T) {
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let go = || {
            barrier.wait();
            op()
        };
        let (a, b) = (scope.spawn(go), scope.spawn(go));
        (a.join().unwrap(), b.join().unwrap())
    })
}

fn acquire_ok(f: &Fixture, run: &str, act: &str, msg: &str) {
    host(f).acquire_deferred_footprint(run, act).expect(msg);
}

fn state_json(f: &Fixture, id: &str) -> Value {
    serde_json::to_value(read_state(f, id)).unwrap()
}

fn requeued_with_holder() -> (Fixture, String) {
    let (f, _) = published_requeue(true);
    let holder = add_holder_task(&f, "Overlapping work in review", TaskStatus::Review);
    (f, holder)
}

fn start_run(f: &Fixture, input: Value, init_state: bool) -> JobRun {
    start_run_gen(f, 1, input, init_state)
}

fn start_run_gen(f: &Fixture, generation: u32, input: Value, init_state: bool) -> JobRun {
    let mut run = host(f)
        .insert_job_run(
            "task_pr_pipeline",
            generation,
            Utc::now(),
            Some(input),
            None,
        )
        .unwrap();
    run.state = JobRunState::Running;
    run.pid = Some(std::process::id());
    run.started_at = Some(Utc::now());
    save_run(f, &run);
    if init_state {
        let state = PipelineState::new(
            run.run_id.clone(),
            run.job_id.clone(),
            run.input.clone().unwrap(),
        );
        write_state(f, &run.run_id, &state);
    }
    run
}

fn record_step(
    f: &Fixture,
    run: &str,
    index: usize,
    id: &str,
    state: JobRunState,
    exit_code: Option<i32>,
    error: Option<(&str, &str)>,
) {
    let (error_code, error_message) = error
        .map(|(c, m)| (Some(c.into()), Some(m.into())))
        .unwrap_or((None, None));
    let params = orbit_store::contract::JobRunStepParams {
        step_index: index,
        target_type: JobTargetType::Activity,
        target_id: id.into(),
        state,
        started_at: Utc::now(),
        finished_at: Utc::now(),
        duration_ms: Some(1),
        exit_code,
        lock_wait_ms: None,
        agent_response_json: None,
        error_code,
        error_message,
    };
    host(f).complete_job_run_step(run, &params).unwrap();
}

fn set_foreign_origin(f: &Fixture) {
    let sql = "UPDATE job_runs SET executed_on_json = ?1 WHERE run_id = ?2";
    let origin = json!({"machine_id":"hm_foreign","machine_name":null}).to_string();
    f.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .with_transaction(|tx| {
            tx.connection()
                .execute(sql, [origin, f.source.run_id.clone()])
                .unwrap();
            Ok(())
        })
        .unwrap();
}

fn reload_config(f: &mut Fixture, edit: impl FnOnce(String) -> String) {
    let config = f.repo.join(".orbit/config.toml");
    let text = edit(std::fs::read_to_string(&config).unwrap());
    std::fs::write(&config, text).unwrap();
    let rt =
        orbit_core::composition::from_roots(&f._root.path().join("global"), &f.repo.join(".orbit"))
            .unwrap();
    let loc = ExecutionLocation {
        machine_id: "hm_fixture".into(),
        machine_name: None,
    };
    f.runtime = orbit_core::runtime::with_automation_execution_location(rt, Some(loc));
}

pub(super) fn add_holder_task(f: &Fixture, title: &str, status: TaskStatus) -> String {
    let params = task::TaskAddParams {
        title: title.into(),
        description: "Changes the same file".into(),
        acceptance_criteria: vec!["Observable".into()],
        plan: "Fixture".into(),
        context_files: vec!["file:source.txt".into()],
        complexity: TaskComplexity::Medium,
        status: Some(TaskStatus::Backlog),
        ..Default::default()
    };
    let id = task::add_task(&f.runtime, params).unwrap().id;
    if status != TaskStatus::Backlog {
        set_status(f, &id, status);
    }
    id
}

pub(super) fn next_deferred(f: &Fixture) -> (JobRun, Value) {
    next_with(
        f,
        json!({"task_ids":[f.task],"footprint_deferred":true,"footprint_wait_seconds":0}),
    )
}

pub(super) fn published_requeue(drained: bool) -> (Fixture, PathBuf) {
    let mut f = if drained {
        Fixture::drained()
    } else {
        Fixture::new()
    };
    let checkout = publication(&mut f);
    requeue(&mut f);
    (f, checkout)
}

pub(super) fn finalize_footprint_hold(
    f: &Fixture,
    run_id: &str,
    activity: &str,
    holder: &str,
    step: usize,
    target: &str,
) {
    let refused = host(f)
        .acquire_deferred_footprint(run_id, activity)
        .unwrap_err();
    assert!(refused.to_string().contains(holder), "{refused}");
    let code = FOOTPRINT_UNAVAILABLE_ERROR_CODE;
    record_step(
        f,
        run_id,
        step,
        target,
        JobRunState::Held,
        None,
        Some((code, &refused.to_string())),
    );
    RunLifecycle::finalize_job_run(&host(f), run_id, JobRunState::Held, Utc::now(), Some(1))
        .unwrap();
    let mut stopped = show_run(f, run_id);
    assert_eq!(stopped.state, JobRunState::Held);
    stopped.pid = None;
    save_run(f, &stopped);
    assert_eq!(get_task(f, &f.task).status, TaskStatus::Backlog);
}

pub(super) fn commit_push_and_reuse_pr(f: &Fixture, run_id: &str, setup: &Value, validate: bool) {
    let checkout = checkout_path(setup);
    assert_eq!(commit_step(f, run_id, setup)["committed"], true);
    if validate {
        let input = json!({
            "job_run_id": run_id, "completed_task_ids": [f.task], "workspace_path": checkout,
            "base_sha": setup["base_sha"], "base_ref": setup["base_ref"],
        });
        assert_eq!(f.action("candidate_validate", input)["decision"], "passed");
    }
    let pushed = push_step(f, run_id, setup);
    assert_eq!(pushed["branch"], f.branch);
    assert_eq!(
        pushed["remote_sha_before"], f.head,
        "publication retains the original branch lease even when the commit is unchanged"
    );
    checkpoint(f, run_id, 4, "push", pushed);
    let head = git_head(&checkout);
    edit_answer(f, |answer| answer["headRefOid"] = json!(head));
    let opened = pr_open_step(f, run_id, setup, &setup["base_sha"]);
    assert_eq!(opened["pr_reused"], true);
    assert_eq!(opened["pr_number"], "17");
}

pub(super) fn save_run(f: &Fixture, run: &JobRun) {
    let mut run = run.clone();
    super::fixture::complete_terminal_timing(&mut run);
    let ws = f.runtime.base().workspace_id().unwrap();
    f.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| tx.job_run().put(&ws, &run, None))
        .unwrap();
}

pub(super) fn checkpoint(f: &Fixture, run: &str, index: u32, id: &str, output: Value) {
    let mut state = read_state(f, run);
    state.record_step(index, JobRunState::Success, Some(output.clone()), None);
    state.record_pipeline_output(id, output);
    write_state(f, run, &state);
    record_step(
        f,
        run,
        index as usize,
        id,
        JobRunState::Success,
        Some(0),
        None,
    );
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
        let close = json!({
            "pr": "17", "workspace_path": f.repo,
            "comment": "Discarded before the fresh delivery.",
        });
        host(f)
            .run_private_vcs_operation("pr.close", close)
            .unwrap();
        let state = host(f)
            .run_private_vcs_operation("pr.status", json!({"pr":"17", "workspace_path":f.repo}))
            .unwrap();
        assert_eq!(state["pull_request"]["state"], "CLOSED");
    }

    // Replace the fixture's illustrative historical run with one whose host
    // actions actually produce every candidate/publication checkpoint.
    let completion = if successful { "review" } else { "done" };
    let mut run = start_run(
        f,
        json!({"task_ids":[f.task],"completion":completion,"auto_fix":auto_fix}),
        true,
    );
    let rid = run.run_id.clone();
    set_status(f, &f.task, TaskStatus::InProgress);
    let setup = worktree_setup(f, &rid);
    checkpoint(f, &rid, 0, "worktree", setup.clone());
    let checkout = checkout_path(&setup);
    if discarded {
        let resumed = f.action("candidate_resume", resume_input(f, &rid, &setup, true));
        assert_eq!(resumed["outcome"], "fresh");
        assert_eq!(resumed["implement"], true);
        assert!(resumed["prior_pull_request"].is_null());
        checkpoint(f, &rid, 6, "resume_candidate", resumed);
    }
    let src = format!("complete published candidate {number}\n");
    std::fs::write(checkout.join("source.txt"), src).unwrap();
    let summary = concat!(
        "Outcome: success\n",
        "Changes: complete the source repair and preserve its public behavior.\n",
        "Assessment: candidate ready for host validation.",
    );
    let update = TaskAutomationUpdate {
        execution_summary: Some(summary.into()),
        ..Default::default()
    };
    update_task(f, &f.task, update);
    checkpoint(f, &rid, 1, "commit", commit_step(f, &rid, &setup));
    if validated {
        // Reproduce routine preparation against a base that advanced after setup.
        push_base_change(
            f,
            "preparation-base.txt",
            "advance before publication\n",
            "advance before preparation",
        );
        f.base = git_head(&f.repo);
    }
    let prep_in = json!({
        "job_run_id": rid, "workspace_path": checkout, "completed_task_ids": [f.task],
        "base": "main", "base_sync": "remote", "authenticate_preparation": validated,
    });
    let prepared = f.action("pr_prepare", prep_in);
    checkpoint(f, &rid, 2, "prepare_branch", prepared.clone());
    let mut sync_input = prepared.clone();
    sync_input["job_run_id"] = json!(rid);
    sync_input["step_id"] = json!("sync_base");
    sync_input["workspace_path"] = json!(checkout);
    sync_input["completed_task_ids"] = json!([f.task]);
    sync_input["preparation"] = prepared;
    let sync = f.action("git_rebase", sync_input);
    checkpoint(f, &rid, 3, "sync_base", sync);
    f.branch = git(&checkout, &["branch", "--show-current"]);
    f.head = git_head(&checkout);
    if validated || successful {
        let val_in = json!({
            "job_run_id": rid, "completed_task_ids": [f.task],
            "workspace_path": checkout, "base_sha": f.base,
        });
        let validation = f.action("candidate_validate", val_in);
        let no_cmds = f
            .runtime
            .base()
            .workflow_required_validation_commands()
            .is_empty();
        assert_eq!(
            validation["decision"],
            if no_cmds {
                "skipped_no_required_commands"
            } else {
                "passed"
            }
        );
        if validated {
            checkpoint(f, &rid, 4, "validate", validation);
            let settled = f.action("review_gate_settle", json!({"admission":{"applies":false}}));
            checkpoint(f, &rid, 5, "review_gate_settle", settled);
        }
    }
    checkpoint(
        f,
        &rid,
        if validated { 6 } else { 4 },
        "push",
        push_step(f, &rid, &setup),
    );
    let pr_url = format!("https://github.com/{slug}/pull/{number}");
    edit_answer(f, |answer| {
        answer["number"] = json!(number.parse::<u64>().unwrap());
        answer["url"] = json!(pr_url);
        answer["headRefName"] = json!(f.branch);
        answer["headRefOid"] = json!(f.head);
    });
    let opened = pr_open_step(f, &rid, &setup, &json!(f.base));
    assert_eq!(opened["pr_created"], true);
    // Reflect the body the public create operation actually sent to the forge.
    let body = std::fs::read_to_string(f._root.path().join("pr-body")).unwrap();
    edit_answer(f, |answer| answer["body"] = json!(body));
    checkpoint(f, &rid, if validated { 7 } else { 5 }, "pr_open", opened);
    let promote = |base_sha: &Value| {
        let input = json!({
            "job_run_id": rid, "completed_task_ids": [f.task], "workspace_path": checkout,
            "head": f.branch, "base": "main", "base_ref": setup["base_ref"],
            "base_sha": base_sha, "pr_number": number, "pr_url": pr_url,
        });
        f.action("pr_promote", input)
    };
    if validated {
        checkpoint(f, &rid, 8, "resume_candidate", Value::Null);
        checkpoint(f, &rid, 9, "promote", promote(&json!(f.base)));
    }
    if successful {
        // As in the review-mode pipeline, promotion finishes the delivery
        // without asking for a merge or running the done-only completion step.
        promote(&setup["base_sha"]);
        stop_run(f, &mut run, JobRunState::Success);
        f.source = show_run(f, &rid);
        f.state = read_state(f, &rid);
        return checkout;
    }
    // A completion observation loses connectivity after the actual publication.
    std::fs::write(&denied, "offline").unwrap();
    let complete_in = json!({
        "job_run_id": rid, "completed_task_ids": [f.task], "workspace_path": checkout,
        "pr_number": number, "completion": "done", "auto_fix": auto_fix, "head": f.branch,
        "published_head_sha": f.head, "base": "main", "max_wait_seconds": 0,
    });
    let host_run = host(f).with_run_id(&rid);
    let failure = orbit_engine::test_support::with_vcs_retry_wait(
        |_| {},
        || {
            execute_deterministic_action(
                &host_run,
                "pr_complete",
                &json!({}),
                &complete_in,
                false,
                &HashMap::new(),
                None,
            )
            .unwrap_err()
        },
    );
    assert!(
        failure.to_string().contains("TLS handshake timeout"),
        "{failure}"
    );
    std::fs::rename(&denied, denied.with_extension("recovered")).unwrap();
    let status = host(f)
        .run_private_vcs_operation("pr.status", json!({"pr":"17","workspace_path":f.repo}))
        .unwrap();
    assert_eq!(
        status["pull_request"]["headRefOid"],
        json!(f.head),
        "final recovery verifies connectivity and the existing PR"
    );
    f.source = show_run(f, &rid);
    f.state = read_state(f, &rid);
    checkout
}

pub(super) fn requeue(f: &mut Fixture) {
    let observed =
        task::final_recovery_revision(f.runtime.stored(), &get_task(f, &f.task)).unwrap();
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
    let (first, second) = run_twice_concurrently(|| {
        task::apply_final_recovery(&f.runtime, &request, Some(&output)).unwrap()
    });
    assert_eq!(first, FinalRecoveryOutcome::Requeued);
    assert_eq!(second, FinalRecoveryOutcome::Requeued);
    assert_eq!(
        task::apply_final_recovery(&f.runtime, &request, Some(&output)).unwrap(),
        FinalRecoveryOutcome::Requeued,
        "lost reply replays the same durable decision"
    );
    stop_run(f, &mut f.source.clone(), JobRunState::Failed);
    f.source = show_run(f, &f.source.run_id);
    f.state = read_state(f, &f.source.run_id);
    assert!(f.state.failure_activity_checkpoint.is_none());
}

pub(super) fn next(f: &Fixture) -> (JobRun, Value) {
    next_with(f, json!({"task_ids":[f.task]}))
}

pub(super) fn next_with(f: &Fixture, input: Value) -> (JobRun, Value) {
    let run = start_run(f, input, true);
    let setup = worktree_setup(f, &run.run_id);
    checkpoint(f, &run.run_id, 0, "worktree", setup.clone());
    (run, setup)
}

pub(super) fn rework_request(f: &Fixture) -> Value {
    let inspection = resume_tool(f, f.request("inspect")).unwrap();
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

fn verify_rework_run(f: &Fixture, id: &str, expected_commands: Value) -> Value {
    f.wait(id);
    let run = show_run(f, id);
    let input = run.input.as_ref().unwrap().clone();
    assert_eq!(input["completion"], "review");
    assert_eq!(input["auto_fix"], false);
    assert_eq!(input["review"]["timing"], "before-landing");
    assert_eq!(
        input["review"]["required_validation_commands"],
        expected_commands
    );
    assert!(
        read_state(f, id).step_states.is_empty(),
        "successful source gates and checkpoints are never inherited"
    );
    input
}

fn verify_rework_publication(f: &Fixture, request: Value, id: &str, original_head: &str) -> String {
    let repaired = super::generations::publish_and_stop(f, id, 1, false);
    assert_ne!(repaired, original_head, "fresh candidate required");
    let adopted = read_state(f, id).pipeline["resume_candidate"].clone();
    assert_eq!(adopted["implement"], true);
    assert_eq!(adopted["reused_branch"], f.branch);
    assert_eq!(adopted["prior_pull_request"], "17");
    let calls = std::fs::read_to_string(f._root.path().join("gh-calls")).unwrap();
    let creates = calls
        .lines()
        .filter(|l| l.starts_with("pr create "))
        .count();
    assert_eq!(creates, 1, "rework reuses original PR");
    let replay = resume_ok(f, request);
    assert_eq!(replay["run_id"], id);
    assert_eq!(replay["replayed"], true);
    repaired
}

fn assert_source_immutable(f: &Fixture, co: &Path, head: &str, run: &Value, msg: &str) {
    assert_eq!(
        serde_json::to_value(show_run(f, &f.source.run_id)).unwrap(),
        *run,
        "{msg}"
    );
    assert_eq!(git_head(co), head);
    f.assert_original();
}

fn successful_publication_requires_fresh_same_pr_implementation() {
    let mut f = Fixture::with_policy("before-landing");
    let original_checkout = publication_inner(&mut f, false, false, true);
    let original = serde_json::to_value(&f.source).unwrap();
    let original_log_path = format!("validation/{}/0.json", f.source.run_id);
    let original_validation = artifact(&f, &original_log_path).unwrap();
    let orig_json: Value = serde_json::from_slice(&original_validation).unwrap();
    assert_eq!(orig_json["exit_code"], 0);
    let original_head = f.head.clone();
    // A current specification is necessary input, but does not itself admit
    // another worker. Only the explicit operator request below grants that.
    update_description(
        &f,
        "Bounded current specification: reduce redundant fixture work while preserving critical behavioral coverage.",
    );
    assert!(submit_resume_run(&f.runtime, &f.source.run_id, Some("operator"), None).is_err());
    let auto_reuse = host(&f).owner_published_candidate(&f.task, Some(&f.source.run_id));
    assert!(
        auto_reuse.is_err(),
        "automatic reuse cannot authorize rework"
    );
    let request = rework_request(&f);
    let mut implicit = request.clone();
    implicit["source_repair"]
        .as_object_mut()
        .unwrap()
        .remove("unmet_acceptance");
    assert!(resume_tool(&f, implicit).is_err());

    let (first, second) = run_twice_concurrently(|| resume_ok(&f, request.clone()));
    assert_eq!(
        first["run_id"], second["run_id"],
        "concurrent requests admit one"
    );
    let id = first["run_id"].as_str().unwrap();
    let input = verify_rework_run(&f, id, json!(["true"]));
    assert!(
        input["__source_repair"]["diagnosis"]
            .as_str()
            .unwrap()
            .contains("1473")
    );

    for field in ["request_key", "unmet_acceptance", "policy_digest"] {
        let mut divergent = request.clone();
        divergent["source_repair"][field] = json!("divergent");
        assert!(
            resume_tool(&f, divergent).is_err(),
            "{field} cannot change authorization"
        );
    }
    let repaired = verify_rework_publication(&f, request, id, &original_head);
    let val_bytes = artifact(&f, &format!("validation/{id}/0.json")).unwrap();
    let validation: Value = serde_json::from_slice(&val_bytes).unwrap();
    assert_eq!(validation["tested_head"], repaired);
    assert_eq!(validation["exit_code"], 0);
    assert_eq!(
        validation["run_id"], id,
        "native evidence belongs to fresh attempt"
    );
    let orig_bytes = artifact(&f, &original_log_path).unwrap();
    assert_eq!(
        orig_bytes, original_validation,
        "prior green evidence preserved"
    );
    assert_source_immutable(
        &f,
        &original_checkout,
        &original_head,
        &original,
        "source execution immutable",
    );

    // A successful repair publication is itself a valid source for a later
    // bounded specification. Its historical admission is provenance, while
    // the new operator decision must bind the current task meaning afresh.
    let mut successful = show_run(&f, id);
    successful.state = JobRunState::Success;
    successful.duration_ms = Some(1);
    save_run(&f, &successful);
    f.source = successful;
    f.head = repaired;
    f.state = read_state(&f, id);
    update_description(
        &f,
        "Second bounded specification after a successful same-PR publication; preserve the original provenance.",
    );
    let mut next_request = rework_request(&f);
    next_request["source_repair"]["request_key"] = json!("successful-generation-2");
    let next_id = run_id_of(&resume_ok(&f, next_request));
    f.wait(&next_id);
    assert_ne!(next_id, id);
    assert!(read_state(&f, &next_id).step_states.is_empty());
    f.assert_original();
}

fn successful_publication_with_no_local_commands_stays_review_only() {
    let mut f = Fixture::with_policy("before-landing");
    reload_config(&mut f, |text| {
        text.replace(
            "required_validation_commands = [\"true\"]",
            "required_validation_commands = []",
        )
    });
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
    let admitted = resume_tool(&f, request.clone())
        .expect("an explicitly empty local-command policy must admit review-only source repair");
    let id = admitted["run_id"].as_str().unwrap();
    let input = verify_rework_run(&f, id, json!([]));
    assert_eq!(input["__source_repair"]["review"], input["review"]);
    verify_rework_publication(&f, request, id, &original_head);
    assert_eq!(get_task(&f, &f.task).status, TaskStatus::Review);
    assert!(
        artifact(&f, &format!("validation/{id}/0.json")).is_none(),
        "no local-command evidence is fabricated when policy configures no commands"
    );
    let calls = std::fs::read_to_string(f._root.path().join("gh-calls")).unwrap();
    assert!(!calls.lines().any(|l| l.starts_with("pr merge ")));
    assert_eq!(
        state_json(&f, &f.source.run_id),
        original_state,
        "source checkpoints remain immutable"
    );
    assert_source_immutable(
        &f,
        &original_checkout,
        &original_head,
        &original_run,
        "successful source execution is immutable",
    );
}

fn successful_rework_refuses_changed_authority_scope_and_publication() {
    let cases = concat!(
        "evidence missing_evidence policy missing_policy scope live foreign claimed ",
        "merged head branch lease checkpoint superseded terminal source",
    );
    for case in cases.split_whitespace() {
        let mut f = Fixture::new();
        publication_inner(&mut f, false, false, true);
        let mut request = rework_request(&f);
        match case {
            "evidence" => request["source_repair"]["unmet_acceptance"] = json!("  "),
            "missing_evidence" => {
                request["source_repair"]
                    .as_object_mut()
                    .unwrap()
                    .remove("unmet_acceptance");
            }
            "missing_policy" => {
                request["source_repair"]
                    .as_object_mut()
                    .unwrap()
                    .remove("policy_digest");
            }
            "policy" => request["source_repair"]["policy_digest"] = json!("obsolete"),
            "source" => request["source_repair"]["binding"]["source_digest"] = json!("forged"),
            "scope" => update_description(&f, "unapproved change since inspection"),
            "live" => {
                f.source.pid = Some(std::process::id());
                save_run(&f, &f.source);
            }
            "foreign" => set_foreign_origin(&f),
            "claimed" => {
                f.source.input.as_mut().unwrap()["claimed"] = json!(true);
                save_run(&f, &f.source);
            }
            "merged" => edit_answer(&f, |a| {
                a["state"] = json!("MERGED");
                a["mergeCommit"] = json!({"oid":f.head});
            }),
            "head" => edit_answer(&f, |a| a["headRefOid"] = json!(f.base)),
            "branch" => edit_answer(&f, |a| a["headRefName"] = json!("foreign")),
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
                write_state(&f, &f.source.run_id, &f.state);
            }
            "superseded" => {
                let mut newer = start_run_gen(&f, 2, json!({"task_ids":[f.task]}), false);
                stop_run(&f, &mut newer, JobRunState::Cancelled);
                let update = TaskAutomationUpdate {
                    job_run_id: Some(newer.run_id),
                    ..Default::default()
                };
                update_task(&f, &f.task, update);
            }
            "terminal" => set_status(&f, &f.task, TaskStatus::Done),
            _ => unreachable!(),
        }
        resume_err_contains(&f, request, "refused", case);
        assert!(
            !has_reservation(&f),
            "{case} must refuse before reserving another worker"
        );
    }
}

fn successful_rework_reconciles_unknown_spawn_reply() {
    let mut f = Fixture::new();
    publication_inner(&mut f, false, false, true);
    let request = rework_request(&f);
    let missing = f
        ._root
        .path()
        .join("missing-worker")
        .to_string_lossy()
        .into_owned();
    install_substitute_pipeline_worker([missing]);
    resume_err_contains(&f, request.clone(), "spawn pipeline worker", "spawn");
    install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let (first, second) = (resume_ok(&f, request.clone()), resume_ok(&f, request));
    assert_eq!(first["run_id"], second["run_id"]);
    assert_eq!(first["replayed"], true);
    let reserved = task_history(&f, &f.task)
        .iter()
        .filter(|e| e.event == "source_repair_reserved")
        .count();
    assert_eq!(reserved, 1);
    f.assert_original();
}

fn successful_rework_binds_current_policy_before_submission_and_source_effects() {
    let mut f = Fixture::with_policy("before-landing");
    publication_inner(&mut f, false, false, true);
    let old_request = rework_request(&f);
    reload_config(&mut f, |text| {
        text.replace(
            "before_landing = true",
            "before_landing = false\nbefore_pr = true",
        )
    });
    resume_err_contains(&f, old_request, "policy_digest", "stale policy");
    assert!(!has_reservation(&f));
    let id = run_id_of(&resume_ok(&f, rework_request(&f)));
    f.wait(&id);
    assert_eq!(
        show_run(&f, &id).input.unwrap()["review"]["timing"],
        "before-pr"
    );
    f.start_actions(&id);
    let setup = worktree_setup(&f, &id);
    reload_config(&mut f, |text| {
        text.replace(
            "required_validation_commands = [\"true\"]",
            "required_validation_commands = [\"false\"]",
        )
    });
    let error = f.action_error("candidate_resume", resume_input(&f, &id, &setup, false));
    assert!(error.contains("current policy"), "{error}");
    assert_eq!(
        git(&checkout_path(&setup), &["branch", "--show-current"]),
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
    let (f, original_checkout) = published_requeue(false);
    let before = serde_json::to_value(&f.state).unwrap();
    let (run, setup) = next(&f);
    adopt(&f, &run.run_id, &setup, false, "resumed_carried", true);
    let preserved_entries = task_history(&f, &f.task)
        .into_iter()
        .filter(|e| e.event == PUBLISHED_OWNER_REQUEUED_EVENT)
        .collect::<Vec<_>>();
    assert_eq!(preserved_entries.len(), 1);
    let preserved = &preserved_entries[0];
    assert_eq!(preserved.by, "system");
    let Some(TaskDecision::PreservedPublication(record)) = &preserved.decision else {
        panic!("expected typed PreservedPublication decision, got {preserved:?}");
    };
    assert_eq!(record.schema_version, 1);
    assert_eq!(record.source_run_id, f.source.run_id);
    assert!(!record.failure_handoff);
    assert_eq!(
        PreservedPublication::from_history_entry(preserved).unwrap(),
        record.clone()
    );
    let note_json: Value = serde_json::from_str(preserved.note.as_deref().unwrap()).unwrap();
    assert_eq!(note_json["schema_version"], 1);
    assert_eq!(note_json["source_run_id"], f.source.run_id);
    assert!(note_json.get("failure_handoff").is_none());
    assert!(
        git(&original_checkout, &["branch", "--show-current"])
            .starts_with(&format!("{}-superseded-", f.branch)),
        "the old checkout and its head remain intact"
    );
    assert_eq!(git_head(&original_checkout), f.head);
    commit_push_and_reuse_pr(&f, &run.run_id, &setup, true);
    assert_eq!(
        state_json(&f, &f.source.run_id),
        before,
        "publication/review/execution evidence is immutable"
    );
}

pub(super) fn failed_requeued_publisher_is_inspected_and_submitted_without_a_successor() {
    let (f, _) = published_requeue(false);
    let task = get_task(&f, &f.task);
    assert_eq!(task.status, TaskStatus::Backlog);
    assert_eq!(task.job_run_id.as_deref(), Some(f.source.run_id.as_str()));

    let inspection = resume_tool(&f, f.request("inspect")).unwrap();
    let binding = inspection["binding"].clone();
    assert_eq!(binding["source_run_id"], f.source.run_id);
    assert!(binding["superseded"].is_null());
    let still_directly_bound = get_task(&f, &f.task);
    assert_eq!(still_directly_bound.status, TaskStatus::Backlog);
    assert_eq!(
        still_directly_bound.job_run_id.as_deref(),
        Some(f.source.run_id.as_str()),
        "inspection must not require or create a successor"
    );

    let admitted = resume_tool(&f, f.submit(binding)).unwrap();
    assert_eq!(admitted["retry_source_run_id"], f.source.run_id);
    assert_ne!(admitted["run_id"], f.source.run_id);
    let run_id = admitted["run_id"].as_str().unwrap();
    f.wait(run_id);
    assert_eq!(
        show_run(&f, run_id).retry_source_run_id.as_deref(),
        Some(f.source.run_id.as_str())
    );
    assert!(has_reservation(&f));
}

pub(super) fn failed_requeued_direct_publisher_retains_authority_and_drift_refusals() {
    for case in ["live", "foreign", "changed", "unacknowledged"] {
        let mut f = Fixture::new();
        publication(&mut f);
        if case == "unacknowledged" {
            stop_run(&f, &mut f.source.clone(), JobRunState::Failed);
            f.source = show_run(&f, &f.source.run_id);
            set_status(&f, &f.task, TaskStatus::Backlog);
        } else {
            requeue(&mut f);
            if case == "live" {
                f.source.pid = Some(std::process::id());
                save_run(&f, &f.source);
            } else if case == "foreign" {
                set_foreign_origin(&f);
            }
        }
        let (input, expected) = if case == "changed" {
            let binding = f.inspect();
            update_description(&f, "changed after source inspection");
            (f.submit(binding), "binding is stale")
        } else {
            (f.request("inspect"), "refused")
        };
        resume_err_contains(&f, input, expected, case);
        assert!(!has_reservation(&f));
    }
}

pub(super) fn published_requeue_refuses_changed_scope_head_and_incomplete_source() {
    for case in ["scope", "head", "before_commit", "lost_checkpoint"] {
        let (mut f, _) = published_requeue(false);
        match case {
            "scope" => update_description(&f, "changed mandate"),
            "head" => edit_answer(&f, |answer| answer["headRefOid"] = json!(f.base)),
            "before_commit" => {
                f.state.pipeline.as_object_mut().unwrap().remove("commit");
                f.state.step_states.insert(1, JobRunState::Failed);
                f.state.step_outputs.remove(&1);
                write_state(&f, &f.source.run_id, &f.state);
            }
            "lost_checkpoint" => {
                f.state.step_states.insert(5, JobRunState::Failed);
                write_state(&f, &f.source.run_id, &f.state);
            }
            _ => unreachable!(),
        }
        let (run, setup) = next(&f);
        let error = f.action_error(
            "candidate_resume",
            resume_input(&f, &run.run_id, &setup, true),
        );
        assert!(error.contains("refused"), "{case}: {error}");
        assert_eq!(
            git(&checkout_path(&setup), &["status", "--porcelain"]),
            "",
            "refusal occurs before replacement implementation"
        );
    }
}

pub(super) fn stopped_successor_is_explicitly_bound_when_repairing_older_publication() {
    let (f, _) = published_requeue(false);
    let source_before = state_json(&f, &f.source.run_id);
    let (mut successor, setup) = next(&f);
    let checkout = checkout_path(&setup);
    std::fs::write(checkout.join("retained.txt"), "interrupted newer work\n").unwrap();
    stop_run(&f, &mut successor, JobRunState::Cancelled);
    let binding = f.inspect();
    assert_eq!(binding["superseded"]["run_id"], successor.run_id);
    let input = f.submit(binding);
    let id = run_id_of(&resume_ok(&f, input.clone()));
    f.wait(&id);
    assert_eq!(
        resume_ok(&f, input)["run_id"],
        id,
        "unknown reply cannot admit a second recovery"
    );
    f.start_actions(&id);
    let repair_setup = worktree_setup(&f, &id);
    let resume_in = resume_input(&f, &id, &repair_setup, false);
    let resumed = f.action("candidate_resume", resume_in.clone());
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["source_run_id"], f.source.run_id);
    assert_eq!(resumed["prior_pull_request"], "17");
    let mut changed = read_state(&f, &successor.run_id);
    changed.step_states.insert(1, JobRunState::Running);
    write_state(&f, &successor.run_id, &changed);
    let refused = f.action_error("candidate_resume", resume_in);
    assert!(
        refused.contains("candidate/publication action"),
        "an attempt before checkpointing invalidates the inspected binding: {refused}"
    );
    assert_eq!(
        std::fs::read_to_string(checkout.join("retained.txt")).unwrap(),
        "interrupted newer work\n"
    );
    assert_eq!(state_json(&f, &f.source.run_id), source_before);
}

pub(super) fn legacy_publication_behind_a_stopped_successor_cannot_start_fresh() {
    // A pre-preservation publication has host evidence and a task PR reference,
    // but no new preservation event. A stopped fresh successor must not hide it.
    let f = Fixture::new();
    set_status(&f, &f.task, TaskStatus::InProgress);
    let (mut successor, _) = next(&f);
    stop_run(&f, &mut successor, JobRunState::Cancelled);
    let binding = f.inspect();
    assert_eq!(binding["source_run_id"], f.source.run_id);
    assert_eq!(binding["superseded"]["run_id"], successor.run_id);
    let mut unpublished = f.request("inspect");
    unpublished["id"] = json!(successor.run_id);
    assert!(
        resume_tool(&f, unpublished).is_err(),
        "a setup-only predecessor cannot be inspected as the publisher"
    );
    let (mut incoming, setup) = next(&f);
    assert_eq!(setup["prior_job_run_id"], successor.run_id);
    let successor_state = read_state(&f, &successor.run_id);
    assert!(successor_state.pipeline.get("worktree").is_some());
    assert!(successor_state.pipeline.get("push").is_none());
    let guidance = f.action_error(
        "candidate_resume",
        resume_input(&f, &incoming.run_id, &setup, true),
    );
    let wrong_pub = format!("publishing run '{}'", successor.run_id);
    assert!(
        guidance.contains("explicit source repair"),
        "known legacy publication requires explicit source selection: {guidance}"
    );
    assert!(
        !guidance.contains(&wrong_pub),
        "an unpublished predecessor cannot be offered as the publishing source: {guidance}"
    );
    assert!(guidance.contains("--discard-candidate"), "{guidance}");
    assert_eq!(
        git(&checkout_path(&setup), &["status", "--porcelain"]),
        "",
        "refusal leaves the incoming checkout untouched"
    );

    // Stop the refused incoming attempt before following the preserving route:
    // explicitly select the original publisher, never the setup-only predecessor.
    stop_run(&f, &mut incoming, JobRunState::Cancelled);
    let listed = run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.list",
        json!({"job_id":"task_pr_pipeline"}),
    )
    .unwrap();
    let publisher = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["run_id"] == f.source.run_id)
        .expect("the older publisher remains available for explicit selection");
    let mut request = f.request("inspect");
    request["id"] = publisher["run_id"].clone();
    let b = resume_ok(&f, request)["binding"].clone();
    assert_eq!(b["source_run_id"], f.source.run_id);
    assert_eq!(b["pull_request"], "17");
    assert_eq!(b["head_sha"], f.head);
    assert_eq!(b["superseded"]["run_id"], incoming.run_id);
}

/// Commit `content` on the published branch in its retained checkout and push
/// it, as Orbit's auto-fix does, and point the PR at the new head.
pub(super) fn move_published_branch(f: &Fixture, checkout: &Path, content: &str) -> String {
    std::fs::write(checkout.join("auto-fix.txt"), content).unwrap();
    git(checkout, &["add", "auto-fix.txt"]);
    git(checkout, &["commit", "-qm", "repair the failed check"]);
    git(checkout, &["push", "-q", "origin", &f.branch]);
    let moved = git(checkout, &["rev-parse", "HEAD"]);
    edit_answer(f, |answer| answer["headRefOid"] = json!(moved));
    moved
}

/// Record a repaired head published on the PR, as the completion watcher does.
pub(super) fn record_auto_fix_push(f: &Fixture, by: &str, from: &str, to: &str, run_id: &str) {
    record_auto_fix_push_on(f, "17", by, from, to, run_id);
}

fn record_auto_fix_push_on(
    f: &Fixture,
    pr_number: &str,
    by: &str,
    from: &str,
    to: &str,
    run_id: &str,
) {
    update_task(
        f,
        &f.task,
        TaskAutomationUpdate {
            append_history: vec![TaskHistoryEntry {
                actor: None,
                at: Utc::now(),
                by: by.into(),
                event: PR_AUTO_FIX_PUSHED_EVENT.into(),
                note: Some(
                    json!({"pr_number":pr_number,"from_head_sha":from,"to_head_sha":to,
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
    );
}

/// A requeue that preserved its publication is admitted past another task's
/// lock on its own file, its gate defers the footprint, and its next run
/// adopts and reuses the existing PR. The lock is taken before any agent that
/// may edit, and only once the other task releases it.
pub(super) fn published_requeue_is_admitted_past_held_locks_and_reuses_its_pr() {
    let (f, holder) = requeued_with_holder();
    assert_readiness_ready(&f);

    let local = reserve_locks(
        &f,
        json!({"task_ids":[f.task],"ttl_seconds":120,"delivery_job":"task_local_pipeline"}),
    );
    assert_eq!(
        (&local["reserved"], &local["footprint_deferred"]),
        (&json!(false), &json!(false)),
        "another delivery job waits on the lock as before: {local}"
    );
    let gate = reserve_pr_gate(&f, false);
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
    let open = host(&f)
        .run_deterministic(
            "gate_starvation_defer",
            &json!({}),
            &json!({"task_ids": [f.task], "reservation": gate}),
            Default::default(),
        )
        .unwrap();
    assert_eq!(open, json!({"deferred": false, "reservation": gate}));

    let (run, setup) = next_deferred(&f);
    adopt(&f, &run.run_id, &setup, false, "resumed_carried", true);
    assert_footprint_refused(
        &f,
        &run.run_id,
        "agent_implement",
        &holder,
        "waits for holder",
    );
    acquire_ok(
        &f,
        &run.run_id,
        "final_recovery",
        "decision-only recovery takes no lock",
    );
    set_status(&f, &holder, TaskStatus::Done);
    acquire_ok(
        &f,
        &run.run_id,
        "agent_implement",
        "holder released footprint",
    );
    set_status(&f, &holder, TaskStatus::Backlog);
    let blocked = reserve_locks(&f, json!({"task_ids":[holder],"ttl_seconds":120}));
    assert_eq!(blocked["reserved"], false);
    assert!(
        blocked["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["held_by"] == "reservation"),
        "the run's reservation holds the file against another writer: {blocked}"
    );
    acquire_ok(
        &f,
        &run.run_id,
        "agent_review_repair",
        "already holds footprint",
    );
    commit_push_and_reuse_pr(&f, &run.run_id, &setup, false);
}

/// An operator's explicit ship of a preserved published delivery overrides
/// the local lock its gate deferred on: the gate keeps the publication, does
/// not defer the footprint to the leaf, and the task's history names the
/// holder. Without the mark the same shipment still defers and waits.
pub(super) fn operator_shipped_published_requeue_overrides_held_local_lock() {
    let (f, holder) = requeued_with_holder();
    let overrides = || {
        task_history(&f, &f.task)
            .into_iter()
            .filter(|e| e.event == "readiness_overridden")
            .map(|e| e.note.unwrap_or_default())
            .collect::<Vec<_>>()
    };

    assert_gate_deferred(&reserve_pr_gate(&f, false), true, "unmarked ship defers");
    assert!(
        overrides().is_empty(),
        "no override expected: {:?}",
        overrides()
    );

    let gate = reserve_pr_gate(&f, true);
    assert_gate_deferred(&gate, false, "operator ship does not defer");
    assert_eq!(gate["reserved_files"], json!([]), "{gate}");
    assert_eq!(
        gate["published_delivery"],
        json!({"source_run_id": f.source.run_id, "pull_request": "17"}),
        "the preserved publication is still carried: {gate}"
    );
    let notes = overrides();
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert!(
        notes[0].contains(&format!("context_lock_conflict (task {} on ", holder)),
        "{notes:?}"
    );

    // The gate forwards `footprint_deferred: false` to the leaf, so its first
    // editing activity takes no footprint wait while the holder still holds.
    let (run, setup) = next_with(
        &f,
        json!({"task_ids":[f.task],"footprint_deferred":gate["footprint_deferred"],"footprint_wait_seconds":0}),
    );
    adopt(&f, &run.run_id, &setup, false, "resumed_carried", false);
    acquire_ok(&f, &run.run_id, "agent_implement", "override skips wait");
}

/// [ORB-24993] A resumed published delivery whose deferred footprint stays
/// busy ends held, and terminal cleanup returns its task to the backlog
/// still bound to that held run. Admission still treats the task as the
/// preserved publication and defers its footprint again, and the next run
/// adopts the same branch and pull request with no operator source repair.
pub(super) fn footprint_held_resume_keeps_the_preserved_publication() {
    let (f, holder) = requeued_with_holder();
    super::crew_redraw::write_provider_limit_crew(&f);

    // The first resumed run adopts the publication and commits, then its
    // review repair waits on the holder until the wait runs out.
    set_status(&f, &f.task, TaskStatus::InProgress);
    let (held, setup) = next_deferred(&f);
    adopt(&f, &held.run_id, &setup, true, "resumed_carried", false);
    let commit = commit_step(&f, &held.run_id, &setup);
    assert_eq!(commit["committed"], true);
    checkpoint(&f, &held.run_id, 1, "commit", commit);
    finalize_footprint_hold(
        &f,
        &held.run_id,
        "agent_review_repair",
        &holder,
        7,
        "complete_pr",
    );
    assert_eq!(
        get_task(&f, &f.task).job_run_id.as_deref(),
        Some(held.run_id.as_str()),
        "the requeue leaves the task bound to the held run"
    );

    // The next admission draws a different pool crew after the limit clears.
    super::crew_redraw::assign_system_crew_to(
        &f,
        CrewSource::Redraw(RedrawReason::Pool),
        None,
        true,
        "sol",
    );

    assert_readiness_ready(&f);
    let gate = reserve_pr_gate(&f, false);
    assert_gate_deferred(&gate, true, "admission defers footprint again");
    assert_eq!(gate["published_delivery"]["source_run_id"], f.source.run_id);

    // Once the holder releases, the next run adopts the same branch and PR.
    set_status(&f, &holder, TaskStatus::Done);
    let (run, setup) = next(&f);
    assert_eq!(setup["prior_job_run_id"], held.run_id);
    adopt(&f, &run.run_id, &setup, true, "resumed_carried", true);
    commit_push_and_reuse_pr(&f, &run.run_id, &setup, false);
}

/// Two resumed runs that deferred the same footprint behind a third task each
/// hold their task `in-progress` and neither holds a file. Once the holder
/// releases, one run takes the footprint and the other is refused by that
/// reservation alone, and takes it when the first releases — neither waits
/// for the other to time out.
pub(super) fn deferred_resumed_runs_behind_one_holder_take_the_footprint_in_turn() {
    let f = Fixture::drained();
    let holder = add_holder_task(&f, "Overlapping work in review", TaskStatus::Review);
    let (first, second) = (
        f.task.clone(),
        add_holder_task(&f, "Second resumed publication", TaskStatus::InProgress),
    );
    set_status(&f, &first, TaskStatus::InProgress);
    let deferred_run = |task: &str| {
        start_run(
            &f,
            json!({"task_ids":[task],"footprint_deferred":true,"footprint_wait_seconds":0}),
            false,
        )
        .run_id
    };
    let (first_run, second_run) = (deferred_run(&first), deferred_run(&second));

    for run in [&first_run, &second_run] {
        assert_footprint_refused(
            &f,
            run,
            "agent_implement",
            &holder,
            "holder holds footprint",
        );
    }
    set_status(&f, &holder, TaskStatus::Done);

    acquire_ok(
        &f,
        &first_run,
        "agent_implement",
        "other waiter holds no file",
    );
    assert_footprint_refused(
        &f,
        &second_run,
        "agent_implement",
        &first,
        "writer excludes second",
    );
    // With no status holder left, the writer's reservation alone excludes it.
    set_status(&f, &first, TaskStatus::Backlog);
    assert_footprint_refused(
        &f,
        &second_run,
        "agent_implement",
        "reservation-",
        "reservation excludes second",
    );

    let locks = run_tool_as_human(&f.runtime, "orbit.task.locks", json!({})).unwrap();
    let res = locks["by_reservation"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["owner_run_id"] == first_run.as_str())
        .expect("the first run holds a reservation with files");
    assert_eq!(res["files"], json!(["file:source.txt"]));
    let release_in = json!({"reservation_id": res["reservation_id"], "model": "codex"});
    assert_eq!(
        run_tool(&f.runtime, "orbit.task.locks.release", release_in).unwrap()["released"],
        true
    );
    acquire_ok(
        &f,
        &second_run,
        "agent_implement",
        "takes released footprint",
    );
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
    let resumed = f.action(
        "candidate_resume",
        resume_input(&f, &run.run_id, &setup, false),
    );
    assert_eq!(resumed["outcome"], "resumed_carried");
    assert_eq!(resumed["reused_head_sha"], repaired);
    checkpoint(&f, &run.run_id, 6, "resume_candidate", resumed);
    let checkout = checkout_path(&setup);
    assert_eq!(
        std::fs::read_to_string(checkout.join("auto-fix.txt")).unwrap(),
        "repaired check\n",
        "the carried candidate includes the recorded repair"
    );
    assert_eq!(commit_step(&f, &run.run_id, &setup)["committed"], true);
    let pushed = push_step(&f, &run.run_id, &setup);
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
    let refused = f.action_error(
        "candidate_resume",
        resume_input(&f, &run.run_id, &setup, false),
    );
    assert!(
        refused.contains("moved"),
        "the unauthenticated move is refused: {refused}"
    );
}

/// Run a resume that needs an editor until its footprint wait runs out: it
/// adopts the publication's branch, commits nothing and ends `held` through
/// the real task cleanup. Returns the run and the base it was set up on.
fn hold_resume_before_a_commit(f: &Fixture, holder: &str) -> (String, String) {
    let (run, setup) = next_deferred(f);
    adopt(f, &run.run_id, &setup, true, "resumed_repaired", false);
    finalize_footprint_hold(
        f,
        &run.run_id,
        "agent_implement",
        holder,
        7,
        "implement_one",
    );
    (run.run_id, setup["base_sha"].as_str().unwrap().to_string())
}

/// A resume that needs an editor renames its own branch, still at its base,
/// onto the publication's branch and only then waits for the footprint. When
/// that wait runs out it has committed nothing, and the next run must still
/// adopt the same branch and pull request. Twice in a row, too. Every other
/// move of the branch stays refused [ORB-42769].
pub(super) fn footprint_held_resume_before_a_commit_keeps_the_pull_request() {
    let (f, holder) = requeued_with_holder();
    // The base moves under the published change, so resuming it needs an editor.
    push_base_change(
        &f,
        "source.txt",
        "conflicting base change\n",
        "conflict with the published change",
    );
    let local_ref = format!("refs/heads/{}", f.branch);

    let (first, base) = hold_resume_before_a_commit(&f, &holder);
    assert_eq!(
        git(&f.repo, &["rev-parse", &local_ref]),
        base,
        "the held run left the publication's branch at its own base"
    );
    let (second, _) = hold_resume_before_a_commit(&f, &holder);

    set_status(&f, &holder, TaskStatus::Done);
    let (run, setup) = next_deferred(&f);
    let input = resume_input(&f, &run.run_id, &setup, true);
    let held_tip = git(&f.repo, &["rev-parse", &local_ref]);
    let tree = format!("{held_tip}^{{tree}}");
    let stray = git(
        &f.repo,
        &[
            "commit-tree",
            &tree,
            "-p",
            &held_tip,
            "-m",
            "unrecorded work",
        ],
    );
    let assert_refused = |needle: &str| {
        let error = f.action_error("candidate_resume", input.clone());
        assert!(error.contains(needle), "{error}");
    };
    let push_origin = |sha: &str| {
        git(
            &f.repo,
            &["push", "-qf", "origin", &format!("{sha}:{local_ref}")],
        );
    };

    // A local tip no held run recorded as its base.
    git(&f.repo, &["update-ref", &local_ref, &stray]);
    assert_refused("retained local branch moved");
    git(&f.repo, &["update-ref", &local_ref, &held_tip]);

    // Held runs that recorded a commit of their own, which is not this tip.
    let recorded = [&first, &second].map(|id| (id, read_state(&f, id)));
    for (id, state) in &recorded {
        let mut committed = state.clone();
        committed.record_pipeline_output("commit", json!({"commit_sha": stray}));
        write_state(&f, id, &committed);
    }
    assert_refused("retained local branch moved");
    for (id, state) in &recorded {
        write_state(&f, id, state);
    }

    // A published branch that no longer names the published head.
    push_origin(&stray);
    assert_refused("source repair refused");
    push_origin(&f.head);

    adopt(&f, &run.run_id, &setup, true, "resumed_repaired", false);
    acquire_ok(&f, &run.run_id, "agent_implement", "the footprint is free");
    std::fs::write(
        checkout_path(&setup).join("source.txt"),
        "conflicting base change\ncomplete published candidate 17\n",
    )
    .unwrap();
    commit_push_and_reuse_pr(&f, &run.run_id, &setup, false);
}

/// A refused source repair holds its run, and nothing resumes it. A task the
/// run left `in-progress` is blocked under the refusal so that it is seen; a
/// task already in another status keeps it [ORB-42769]. That block waits for
/// the operator, so the recovery backstop does not own it as it owns the block
/// of an ordinary failed run [ORB-43161].
pub(super) fn source_repair_hold_blocks_only_an_in_progress_task() {
    use JobRunState as R;
    use TaskStatus as S;
    let refusal = DeliveryRefusal::SourceRepairDecision.error_code();
    let cases = [
        (S::InProgress, R::Held, refusal, S::Blocked, false),
        (S::Backlog, R::Held, refusal, S::Backlog, false),
        (S::InProgress, R::Failed, "STEP_FAILED", S::Blocked, true),
    ];
    for (before, ends, code, after, recoverable) in cases {
        let (f, _) = published_requeue(true);
        let (run, _) = next(&f);
        set_status(&f, &f.task, before);
        let err = Some((code, "retained local branch moved"));
        record_step(&f, &run.run_id, 6, "resume_candidate", ends, None, err);
        RunLifecycle::finalize_job_run(&host(&f), &run.run_id, ends, Utc::now(), Some(1)).unwrap();
        assert_eq!(show_run(&f, &run.run_id).state, ends);
        assert_eq!(get_task(&f, &f.task).status, after, "from {before:?}");
        let noted = task_history(&f, &f.task).iter().any(|entry| {
            entry.note.as_deref().is_some_and(|note| {
                note.contains(&run.run_id) && note.contains("retained local branch moved")
            })
        });
        assert_eq!(noted, after == S::Blocked, "from {before:?}");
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

/// Prepare a stopped owner run `S` that adopted `R0`'s preserved PR #17,
/// committed a change (including a host-widened selector), pushed `pushed_head`
/// to `f.branch`, and stopped before `pr_open`, plus a live resumed run `E`
/// created through `submit_resume_run`.
fn resumed_adopted_pr_setup() -> (Fixture, JobRun, Value, String, String) {
    let (f, _) = published_requeue(false);
    let (mut owner, setup) = next(&f);
    adopt(&f, &owner.run_id, &setup, false, "resumed_carried", true);
    let checkout = checkout_path(&setup);
    std::fs::write(checkout.join("outside.txt"), "resumed adoption repair\n").unwrap();
    let committed = commit_step(&f, &owner.run_id, &setup);
    assert_eq!(committed["committed"], true);
    checkpoint(&f, &owner.run_id, 1, "commit", committed);
    let pushed = push_step(&f, &owner.run_id, &setup);
    assert_eq!(pushed["branch"], f.branch);
    assert_eq!(pushed["remote_sha_before"], f.head);
    let pushed_head = git_head(&checkout);
    assert_ne!(pushed_head, f.head);
    checkpoint(&f, &owner.run_id, 4, "push", pushed);
    let resumed_id = resume_stopped_owner(&f, &mut owner);
    (f, owner, setup, resumed_id, pushed_head)
}

/// Wait until the supervisor of `run_id`'s exited substitute worker is done
/// with the task. It blocks the task only after it has written the run's
/// terminal state, so a fixture that revives the run on that state alone can
/// have its own task status overwritten.
fn wait_for_dead_worker_cleanup(f: &Fixture, run_id: &str) {
    f.wait(run_id);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let status = get_task(f, &f.task).status;
        if status == TaskStatus::Blocked {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "run {run_id} ended, but its supervisor did not block task {} within 10 s: \
             the task is still {status}",
            f.task
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Stop `owner` and resume it, returning the id of the live resumed run.
fn resume_stopped_owner(f: &Fixture, owner: &mut JobRun) -> String {
    stop_run(f, owner, JobRunState::Failed);
    *owner = show_run(f, &owner.run_id);

    install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let resumed_id = submit_resume_run(&f.runtime, &owner.run_id, Some("operator"), None)
        .unwrap()
        .run_id;
    wait_for_dead_worker_cleanup(f, &resumed_id);
    let mut resumed = show_run(f, &resumed_id);
    assert_eq!(
        resumed.retry_source_run_id.as_deref(),
        Some(owner.run_id.as_str())
    );
    resumed.state = JobRunState::Running;
    resumed.finished_at = None;
    resumed.pid = Some(std::process::id());
    save_run(f, &resumed);
    set_status(f, &f.task, TaskStatus::InProgress);
    assert_eq!(
        get_task(f, &f.task).job_run_id.as_deref(),
        Some(owner.run_id.as_str()),
        "resume keeps the task bound to the worktree owner"
    );
    resumed_id
}

fn pr_open_resumed(
    f: &Fixture,
    executing_run_id: &str,
    owner_run_id: &str,
    setup: &Value,
    head: &str,
) -> Result<Value, orbit_common::OrbitError> {
    let checkout = checkout_path(setup);
    let input = json!({
        "run_id": executing_run_id,
        "job_run_id": owner_run_id,
        "workspace_path": checkout,
        "completed_task_ids": [f.task],
        "head": head,
        "base": "main",
        "base_ref": setup["base_ref"],
        "base_sha": setup["base_sha"],
    });
    execute_deterministic_action(
        &host(f).with_run_id(executing_run_id),
        "pr_open",
        &json!({}),
        &input,
        false,
        &HashMap::new(),
        None,
    )
}

/// A run resuming a source run that adopted a published PR passes `pr_open`
/// (including settling lag from the recorded push and multi-hop retries) and
/// reuses that PR instead of opening another [ORB-43633].
pub(super) fn resumed_adopted_pr_passes_pr_open_and_reuses_pr() {
    let (f, owner, setup, resumed_id, pushed_head) = resumed_adopted_pr_setup();
    let pr_creates = || {
        std::fs::read_to_string(f._root.path().join("gh-calls"))
            .unwrap()
            .lines()
            .filter(|line| line.starts_with("pr create "))
            .count()
    };
    assert_eq!(pr_creates(), 1, "only the original publisher created PR 17");

    // While PR metadata still lags at the adopted head, settling uses the
    // delivery's own recorded push checkpoint and converges to `pushed_head`.
    let answer_path = f.answer.clone();
    let converged_head = pushed_head.clone();
    let waits = std::rc::Rc::new(std::cell::Cell::new(0));
    let waited = waits.clone();
    let opened = orbit_engine::test_support::with_vcs_retry_wait(
        move |_| {
            waited.set(waited.get() + 1);
            let mut answer: Value =
                serde_json::from_slice(&std::fs::read(&answer_path).unwrap()).unwrap();
            answer["headRefOid"] = json!(converged_head);
            std::fs::write(&answer_path, answer.to_string()).unwrap();
        },
        || pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, &f.branch).unwrap(),
    );
    assert_eq!(waits.get(), 1, "settling waited once for the recorded push");
    assert_eq!(opened["decision"], "reused");
    assert_eq!(opened["pr_reused"], true);
    assert_eq!(opened["pr_created"], false);
    assert_eq!(opened["pr_number"], "17");
    assert_eq!(opened["head"], f.branch);
    assert_eq!(pr_creates(), 1, "resumed pr_open must not open a second PR");

    // A second-hop resume (E2 -> E -> S) with the task in `review` also
    // authenticates through the retry lineage, pushes an update on the same
    // branch, and reuses the same PR without opening another.
    let mut first_resume = show_run(&f, &resumed_id);
    stop_run(&f, &mut first_resume, JobRunState::Failed);
    install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);
    let second_id = submit_resume_run(&f.runtime, &resumed_id, Some("operator"), None)
        .unwrap()
        .run_id;
    wait_for_dead_worker_cleanup(&f, &second_id);
    let mut second = show_run(&f, &second_id);
    second.state = JobRunState::Running;
    second.finished_at = None;
    second.pid = Some(std::process::id());
    save_run(&f, &second);
    set_status(&f, &f.task, TaskStatus::Review);
    let checkout = checkout_path(&setup);
    std::fs::write(checkout.join("source.txt"), "second-hop resumed update\n").unwrap();
    git(&checkout, &["add", "source.txt"]);
    git(&checkout, &["commit", "-qm", "second-hop resumed update"]);
    let updated_head = git_head(&checkout);
    let updated_push = execute_deterministic_action(
        &host(&f).with_run_id(&second_id),
        "git_push",
        &json!({}),
        &json!({
            "run_id": second_id,
            "job_run_id": owner.run_id,
            "completed_task_ids": [f.task],
            "workspace_path": checkout,
            "branch": f.branch,
            "base": "main",
            "base_ref": setup["base_ref"],
            "lease_remote_sha": pushed_head,
            "pr_number": "17",
        }),
        false,
        &HashMap::new(),
        None,
    )
    .unwrap();
    assert_eq!(updated_push["local_sha"], updated_head);
    checkpoint(&f, &second_id, 4, "push", updated_push);
    edit_answer(&f, |answer| answer["headRefOid"] = json!(updated_head));
    let reopened = pr_open_resumed(&f, &second_id, &owner.run_id, &setup, &f.branch).unwrap();
    assert_eq!(reopened["pr_reused"], true);
    assert_eq!(reopened["pr_created"], false);
    assert_eq!(reopened["pr_number"], "17");
    assert_eq!(
        pr_creates(),
        1,
        "multi-hop resume must not open a second PR"
    );
}

/// Every fail-closed refusal stays enforced when a resumed run authenticates
/// its source run's adopted publication binding [ORB-43633].
pub(super) fn resumed_adopted_pr_retains_every_authority_refusal() {
    let (f, owner, setup, resumed_id, pushed_head) = resumed_adopted_pr_setup();
    edit_answer(&f, |answer| answer["headRefOid"] = json!(pushed_head));
    let original_owner = show_run(&f, &owner.run_id);
    let original_owner_state = read_state(&f, &owner.run_id);
    let original_resumed = show_run(&f, &resumed_id);
    let original_resumed_state = read_state(&f, &resumed_id);
    let original_source_state = read_state(&f, &f.source.run_id);
    let original_answer = std::fs::read_to_string(&f.answer).unwrap();
    let original_description = get_task(&f, &f.task).description;
    let job_path = f
        ._root
        .path()
        .join("global/resources/jobs/task_pr_pipeline.yaml");
    let original_yaml = std::fs::read_to_string(&job_path).unwrap();

    // 1. A run outside the source run's recorded retry lineage:
    // (a) unrelated run without a published binding,
    let unrelated = start_run(&f, json!({"task_ids":[f.task]}), true);
    let err = pr_open_resumed(&f, &unrelated.run_id, &owner.run_id, &setup, &f.branch)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("published adoption authority changed"),
        "unrelated run without binding: {err}"
    );
    // (b) unrelated run with a copied published binding,
    let mut forged_state = original_resumed_state.clone();
    forged_state.run_id = unrelated.run_id.clone();
    write_state(&f, &unrelated.run_id, &forged_state);
    let err = pr_open_resumed(&f, &unrelated.run_id, &owner.run_id, &setup, &f.branch)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("published adoption authority changed"),
        "unrelated run with copied binding: {err}"
    );
    // (c) self-cycle in retry_source_run_id,
    let mut cyclic = original_resumed.clone();
    cyclic.retry_source_run_id = Some(resumed_id.clone());
    save_run(&f, &cyclic);
    let err = pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, &f.branch)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("published adoption authority changed"),
        "cyclic lineage: {err}"
    );
    save_run(&f, &original_resumed);
    // (d) non-terminal ancestor in the retry lineage.
    let mut live_owner = original_owner.clone();
    live_owner.state = JobRunState::Running;
    live_owner.finished_at = None;
    save_run(&f, &live_owner);
    let err = pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, &f.branch)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("published adoption authority changed"),
        "non-terminal ancestor: {err}"
    );
    save_run(&f, &original_owner);

    // 2. A changed task digest:
    update_description(&f, "changed scope after adoption");
    let err = pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, &f.branch)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("published adoption authority changed"),
        "changed task digest: {err}"
    );
    update_description(&f, &original_description);

    // 3. A head, branch or pull request that differs from the binding other
    //    than by this delivery's own recorded push:
    // (a) foreign PR head,
    edit_answer(&f, |a| a["headRefOid"] = json!("a".repeat(40)));
    let err = pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, &f.branch)
        .unwrap_err()
        .to_string();
    assert!(err.contains("headRefOid"), "foreign PR head: {err}");
    std::fs::write(&f.answer, &original_answer).unwrap();
    // (b) lagging PR head without a recorded push checkpoint,
    let mut no_push = original_resumed_state.clone();
    no_push.pipeline.as_object_mut().unwrap().remove("push");
    no_push.step_outputs.remove(&4);
    write_state(&f, &resumed_id, &no_push);
    edit_answer(&f, |a| a["headRefOid"] = json!(f.head));
    let err = orbit_engine::test_support::with_vcs_retry_wait(
        |_| panic!("unrecorded push must not wait"),
        || {
            pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, &f.branch)
                .unwrap_err()
                .to_string()
        },
    );
    assert!(err.contains("headRefOid"), "unrecorded push head: {err}");
    write_state(&f, &resumed_id, &original_resumed_state);
    std::fs::write(&f.answer, &original_answer).unwrap();
    // (c) differing PR branch and differing prepared head branch,
    edit_answer(&f, |a| a["headRefName"] = json!("other-branch"));
    let err = pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, &f.branch)
        .unwrap_err()
        .to_string();
    assert!(err.contains("headRefName"), "differing PR branch: {err}");
    std::fs::write(&f.answer, &original_answer).unwrap();
    let checkout = checkout_path(&setup);
    git(&checkout, &["checkout", "-qb", "other-branch"]);
    let err = pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, "other-branch")
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("prepared_head_branch"),
        "differing prepared head branch: {err}"
    );
    git(&checkout, &["checkout", "-q", &f.branch]);
    git(&checkout, &["branch", "-D", "other-branch"]);
    // (d) differing PR number/URL,
    edit_answer(&f, |a| {
        a["number"] = json!(18);
        a["url"] = json!("https://github.com/owner/repository/pull/18");
    });
    let err = pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, &f.branch)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("number") && err.contains("url"),
        "differing PR identity: {err}"
    );
    std::fs::write(&f.answer, &original_answer).unwrap();

    // 4. A changed source digest:
    let mut tampered_source = original_source_state.clone();
    tampered_source.pipeline["push"]["local_sha"] = json!(f.base);
    write_state(&f, &f.source.run_id, &tampered_source);
    let err = pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, &f.branch)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("immutable published source changed"),
        "changed source digest: {err}"
    );
    write_state(&f, &f.source.run_id, &original_source_state);

    // 5. A run that is already terminal:
    let mut terminal = original_resumed.clone();
    stop_run(&f, &mut terminal, JobRunState::Failed);
    let err = pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, &f.branch)
        .unwrap_err()
        .to_string();
    assert!(err.contains("terminal"), "terminal run at pr_open: {err}");
    let err = host(&f)
        .owner_publication_binding(&resumed_id)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("published adoption authority changed"),
        "terminal run at binding reader: {err}"
    );
    save_run(&f, &original_resumed);

    // 6. A binding from another workspace or machine:
    for (field, value) in [("workspace_id", "ws_foreign"), ("machine_id", "hm_foreign")] {
        let mut bad_owner = original_owner_state.clone();
        bad_owner.pipeline["resume_candidate"]["published_binding"][field] = json!(value);
        bad_owner
            .step_outputs
            .insert(6, bad_owner.pipeline["resume_candidate"].clone());
        let mut bad_resumed = original_resumed_state.clone();
        bad_resumed.pipeline["resume_candidate"] = bad_owner.pipeline["resume_candidate"].clone();
        bad_resumed
            .step_outputs
            .insert(6, bad_resumed.pipeline["resume_candidate"].clone());
        write_state(&f, &owner.run_id, &bad_owner);
        write_state(&f, &resumed_id, &bad_resumed);
        let err = pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, &f.branch)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("immutable published source changed"),
            "foreign binding {field}: {err}"
        );
    }
    write_state(&f, &owner.run_id, &original_owner_state);
    write_state(&f, &resumed_id, &original_resumed_state);

    // 7. An adoption step that cannot be authenticated:
    // (a) owner's resume_candidate step not successful,
    let mut bad_owner_step = original_owner_state.clone();
    bad_owner_step.step_states.insert(6, JobRunState::Failed);
    write_state(&f, &owner.run_id, &bad_owner_step);
    let err = pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, &f.branch)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("published adoption authority changed"),
        "unauthenticated owner adoption step: {err}"
    );
    write_state(&f, &owner.run_id, &original_owner_state);
    // (b) executing run's step output disagrees with pipeline output,
    let mut bad_resumed_step = original_resumed_state.clone();
    bad_resumed_step
        .step_outputs
        .insert(6, json!({"phase": "candidate_resume"}));
    write_state(&f, &resumed_id, &bad_resumed_step);
    let err = pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, &f.branch)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("published adoption authority changed"),
        "unauthenticated resumed adoption step output: {err}"
    );
    write_state(&f, &resumed_id, &original_resumed_state);
    // (c) job definition replaces candidate_resume with another activity.
    std::fs::write(
        &job_path,
        original_yaml.replace(
            "id: resume_candidate, target: 'activity:candidate_resume'",
            "id: resume_candidate, target: 'activity:git_commit'",
        ),
    )
    .unwrap();
    let err = pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, &f.branch)
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("published adoption authority changed"),
        "unauthenticated adoption step definition: {err}"
    );
    std::fs::write(&job_path, &original_yaml).unwrap();

    // After restoring every tampered input, pr_open succeeds and creates no new PR.
    let opened = pr_open_resumed(&f, &resumed_id, &owner.run_id, &setup, &f.branch).unwrap();
    assert_eq!(opened["pr_reused"], true);
    assert_eq!(opened["pr_created"], false);
    assert_eq!(opened["pr_number"], "17");
    let creates = std::fs::read_to_string(f._root.path().join("gh-calls"))
        .unwrap()
        .lines()
        .filter(|line| line.starts_with("pr create "))
        .count();
    assert_eq!(creates, 1, "refusals and retry must never open a second PR");
}

/// Move checkout, remote branch and pull request to one new commit.
fn publish_unrecorded_head(f: &Fixture, setup: &Value, content: &str) -> String {
    let checkout = checkout_path(setup);
    std::fs::write(checkout.join("source.txt"), content).unwrap();
    git(&checkout, &["add", "source.txt"]);
    git(&checkout, &["commit", "-qm", "another head"]);
    git(
        &checkout,
        &[
            "push",
            "-q",
            "origin",
            &format!("HEAD:refs/heads/{}", f.branch),
        ],
    );
    let head = git_head(&checkout);
    edit_answer(f, |answer| answer["headRefOid"] = json!(head));
    head
}

/// `pr_open` refuses the current head on its first look, without waiting.
fn assert_unrecorded_head_refused(f: &Fixture, run_id: &str, owner_id: &str, setup: &Value) {
    let error = orbit_engine::test_support::with_vcs_retry_wait(
        |_| panic!("an unrecorded head must not wait"),
        || {
            pr_open_resumed(f, run_id, owner_id, setup, &f.branch)
                .unwrap_err()
                .to_string()
        },
    );
    assert!(error.contains("(recorded_head)"), "{error}");
}

fn assert_reuses_pr(f: &Fixture, run_id: &str, owner_id: &str, setup: &Value) {
    let opened = pr_open_resumed(f, run_id, owner_id, setup, &f.branch).unwrap();
    assert_eq!(opened["pr_reused"], true);
    assert_eq!(opened["pr_number"], "17");
}

/// The run that adopted the pull request needs its own record of a head that
/// checkout and pull request agree on.
pub(super) fn adopting_run_refuses_a_head_it_did_not_record() {
    let (f, _) = published_requeue(false);
    let (owner, setup) = next(&f);
    let id = &owner.run_id;
    adopt(&f, id, &setup, false, "resumed_carried", true);
    let checkout = checkout_path(&setup);
    std::fs::write(checkout.join("outside.txt"), "repair\n").unwrap();
    let committed = commit_step(&f, id, &setup);
    checkpoint(&f, id, 1, "commit", committed);
    let pushed = push_step(&f, id, &setup);
    checkpoint(&f, id, 4, "push", pushed);
    edit_answer(&f, |answer| {
        answer["headRefOid"] = json!(git_head(&checkout));
    });
    assert_reuses_pr(&f, id, id, &setup);

    // The same output under another successful step is no push checkpoint.
    let recorded = read_state(&f, id);
    let mut misplaced = recorded.clone();
    let push = misplaced.step_outputs.remove(&4).unwrap();
    misplaced.step_states.remove(&4);
    misplaced.step_outputs.insert(3, push);
    misplaced.step_states.insert(3, JobRunState::Success);
    write_state(&f, id, &misplaced);
    assert_unrecorded_head_refused(&f, id, id, &setup);
    write_state(&f, id, &recorded);

    publish_unrecorded_head(&f, &setup, "unrecorded change\n");
    assert_unrecorded_head_refused(&f, id, id, &setup);
}

/// A resumed run needs the same record, and a recorded auto-fix push of its
/// lineage is one: written by the host for this pull request, and contiguous
/// from the recorded push.
pub(super) fn resumed_run_accepts_only_a_head_its_delivery_recorded() {
    let (f, owner, setup, resumed, pushed) = resumed_adopted_pr_setup();
    edit_answer(&f, |answer| answer["headRefOid"] = json!(pushed));
    assert_reuses_pr(&f, &resumed, &owner.run_id, &setup);

    let repaired = publish_unrecorded_head(&f, &setup, "repaired check\n");
    assert_unrecorded_head_refused(&f, &resumed, &owner.run_id, &setup);
    record_auto_fix_push(&f, "system", &pushed, &repaired, "jrun-elsewhere");
    record_auto_fix_push_on(&f, "18", "system", &pushed, &repaired, &owner.run_id);
    record_auto_fix_push(&f, "human:someone", &pushed, &repaired, &owner.run_id);
    assert_unrecorded_head_refused(&f, &resumed, &owner.run_id, &setup);

    // Two recorded pushes count only in the order that advanced the branch.
    let second = publish_unrecorded_head(&f, &setup, "second repair\n");
    record_auto_fix_push(&f, "system", &repaired, &second, &owner.run_id);
    record_auto_fix_push(&f, "system", &pushed, &repaired, &owner.run_id);
    assert_unrecorded_head_refused(&f, &resumed, &owner.run_id, &setup);
    record_auto_fix_push(&f, "system", &repaired, &second, &owner.run_id);
    assert_reuses_pr(&f, &resumed, &owner.run_id, &setup);

    let detached = publish_unrecorded_head(&f, &setup, "repaired again\n");
    record_auto_fix_push(&f, "system", &"a".repeat(40), &detached, &owner.run_id);
    assert_unrecorded_head_refused(&f, &resumed, &owner.run_id, &setup);
}

/// Wait once for the pull request to name the recorded push, let `converge`
/// decide whether it does, then publish a recorded repair and open again.
fn reopen_at_a_repair_after_a_wait(converge: bool) -> Result<Value, orbit_common::OrbitError> {
    let (f, owner, setup, resumed, pushed) = resumed_adopted_pr_setup();
    let (answer, converged) = (f.answer.clone(), pushed.clone());
    let first = orbit_engine::test_support::with_vcs_retry_wait(
        move |_| {
            if converge {
                let mut live: Value =
                    serde_json::from_slice(&std::fs::read(&answer).unwrap()).unwrap();
                live["headRefOid"] = json!(converged);
                std::fs::write(&answer, live.to_string()).unwrap();
            }
        },
        || pr_open_resumed(&f, &resumed, &owner.run_id, &setup, &f.branch),
    );
    assert_eq!(first.is_ok(), converge, "{first:?}");
    let repaired = publish_unrecorded_head(&f, &setup, "repaired check\n");
    record_auto_fix_push(&f, "system", &pushed, &repaired, &owner.run_id);
    pr_open_resumed(&f, &resumed, &owner.run_id, &setup, &f.branch)
}

/// A wait that settled binds nothing published after it.
pub(super) fn settled_wait_does_not_refuse_a_later_recorded_repair() {
    let opened = reopen_at_a_repair_after_a_wait(true).unwrap();
    assert_eq!(opened["pr_reused"], true);
}

/// A wait that never settled still holds the head it waited for.
pub(super) fn unsettled_wait_refuses_a_later_head() {
    let error = reopen_at_a_repair_after_a_wait(false)
        .unwrap_err()
        .to_string();
    assert!(error.contains("successful_push"), "{error}");
}

/// A head only the failure handoff pushed is not this delivery's record. The
/// pipeline opens the pull request only after a successful push checkpoint, so
/// a resume from an earlier step records the head the handoff left itself.
pub(super) fn failure_handoff_push_counts_only_once_the_push_step_records_it() {
    let (f, _) = published_requeue(false);
    let (mut owner, setup) = next(&f);
    let id = owner.run_id.clone();
    adopt(&f, &id, &setup, false, "resumed_carried", true);
    let checkout = checkout_path(&setup);
    std::fs::write(checkout.join("outside.txt"), "repair\n").unwrap();
    let committed = commit_step(&f, &id, &setup);
    checkpoint(&f, &id, 1, "commit", committed);
    let handoff = f.action(
        "pr_failure_handoff",
        json!({
            "run_id": id, "failed_step_id": "review", "activity_name": "agent_review_repair",
            "error_code": "execution", "error_message": "review stopped",
            "job_input": owner.input, "pipeline": read_state(&f, &id).pipeline,
        }),
    );
    let head = git_head(&checkout);
    assert_eq!(handoff["head_sha"], head, "{handoff}");
    let remote = git(&checkout, &["ls-remote", "origin", &f.branch]);
    assert!(remote.starts_with(&head), "the handoff pushed: {remote}");
    edit_answer(&f, |answer| answer["headRefOid"] = json!(head));

    let resumed = resume_stopped_owner(&f, &mut owner);
    assert_unrecorded_head_refused(&f, &resumed, &id, &setup);
    let pushed = execute_deterministic_action(
        &host(&f).with_run_id(&resumed),
        "git_push",
        &json!({}),
        &json!({
            "run_id": resumed, "job_run_id": id, "completed_task_ids": [f.task],
            "workspace_path": checkout, "branch": f.branch, "base": "main",
            "base_ref": setup["base_ref"],
        }),
        false,
        &HashMap::new(),
        None,
    )
    .unwrap();
    checkpoint(&f, &resumed, 4, "push", pushed);
    assert_reuses_pr(&f, &resumed, &id, &setup);
}

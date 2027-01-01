//! Shipped pipeline steps run between scripted stubs, as the PR landing scenarios drive them.

use super::*;

pub(super) fn det_catalog(entries: &[(&str, &str)]) -> V2ActivityCatalog {
    let mut catalog = V2ActivityCatalog::new();
    for &(name, act) in entries {
        catalog.insert(
            name.to_string(),
            ActivityV2 {
                description: format!("`{name}` fixture"),
                input_schema_json: Value::Null,
                output_schema_json: Value::Null,
                fs_profile: None,
                spec: ActivityV2Spec::Deterministic(DeterministicSpec {
                    action: act.to_string(),
                    config: Value::Null,
                }),
            },
        );
    }
    catalog
}

pub(super) fn landing_host(fx: &Fixture, pipeline: &str) -> DeliveryHost {
    let status = if pipeline.contains("claimed") {
        TaskStatus::InProgress
    } else {
        TaskStatus::Review
    };
    let host = DeliveryHost::new(&fx.repo, status);
    host.publish_pr(TASK_ID);
    host
}

pub(super) fn asset_text(dir: &str, file: &str) -> String {
    fs::read_to_string(workspace_root().join(dir).join(file)).unwrap()
}

pub(super) fn activity_catalog(names: &[&str]) -> V2ActivityCatalog {
    let mut catalog = V2ActivityCatalog::new();
    for name in names {
        let yaml = asset_text(
            "crates/orbit-core/assets/activities",
            &format!("{name}.yaml"),
        );
        let asset = load_activity_asset(&yaml).unwrap();
        catalog.insert(asset.name, asset.spec);
    }
    catalog
}

pub(super) fn shipped_job(pipeline: &str) -> JobV2 {
    load_job_asset(&asset_text("crates/orbit-core/assets/jobs", pipeline))
        .unwrap()
        .spec
}

pub(super) fn stub_step(id: &str) -> Value {
    let act = format!("test_stub_{id}");
    json!({"id": id, "spec": {"type": "deterministic", "action": act, "config": {}}})
}

pub(super) fn run_job(host: &DeliveryHost, job: &JobV2) -> Result<(), String> {
    let audit = tempfile::tempdir().unwrap();
    let (writer, _, _) = build_writer_and_sinks(audit.path(), RUN_ID);
    let job_in = json!({"task_ids": [TASK_ID], "base_sync": "local"});
    match execute_job_with_resume(job, job_in, RUN_ID, writer, host, None) {
        Ok(outcome) if outcome.success => Ok(()),
        Ok(outcome) => Err(outcome.message.unwrap_or_default()),
        Err(error) => Err(error.to_string()),
    }
}

/// The shipped pipeline's real `landing_push` step, with the stubs its templates read, and that
/// pipeline's real failure activity.
pub(super) fn run_shipped_landing_push(
    fx: &Fixture,
    host: &DeliveryHost,
    pipeline: &str,
) -> Result<(), String> {
    let wt = json!({"job_run_id": RUN_ID, "workspace_path": fx.repo, "base_sha": fx.base_sha});
    let sb = json!({
        "head": BRANCH, "base": BASE, "base_ref": BASE,
        "base_sha": fx.base_sha, "rewritten": false,
    });
    let push = json!({
        "branch": BRANCH, "local_sha": fx.candidate,
        "phase": "push", "decision": "reused_current",
    });
    let settle = json!({
        "reviewer_fixed": true,
        "reviewed_head_sha": fx.head(),
        "owed_hosted_checks": [],
    });
    host.script_all(&rows_by_name! {
        "test_stub_worktree" => (wt);
        "test_stub_sync_base" => (sb);
        "test_stub_push" => (push);
        "test_stub_pr_open" => (json!({"pr_number": PR_NUMBER}));
        "test_stub_landing_review_gate_settle" => (settle);
        "test_stub_implement_one" => (json!({"summary": "implemented"}))
    });
    let shipped = shipped_job(pipeline);
    let mut landing = shipped
        .steps
        .iter()
        .find(|step| step.id == "landing_push")
        .cloned()
        .unwrap_or_else(|| panic!("{pipeline} has no landing_push"));
    landing.recovery_activity = None;
    let steps: Vec<_> = "worktree sync_base push pr_open landing_review_gate_settle implement_one"
        .split_whitespace()
        .map(stub_step)
        .collect();
    let mut job = job_asset(Value::Array(steps));
    job.steps.push(landing);
    job.failure_activity = shipped.failure_activity.clone();
    let catalog = activity_catalog(&["git_push", "pr_failure_handoff", "claim_candidate_carry"]);
    resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
    run_job(host, &job)
}

/// Run the shipped PR pipeline's `implement_bundle` and `validate` steps once, between scripted
/// worktree, resume, commit and base-sync steps.
pub(super) fn run_implementation(
    fx: &Fixture,
    host: &DeliveryHost,
    implementation: Option<Value>,
) -> Result<(), String> {
    run_shipped_implementation(fx, host, implementation, false)
}

/// [`run_implementation`] through the claimed PR pipeline, whose implementer runs in claimed mode
/// and whose `validate` is the engine's own `claim_validate`, on this claim host before publication
/// [ORB-15587].
pub(super) fn run_claimed_implementation(
    fx: &Fixture,
    host: &DeliveryHost,
    implementation: Value,
) -> Result<(), String> {
    run_shipped_implementation(fx, host, Some(implementation), true)
}

pub(super) fn run_shipped_implementation(
    fx: &Fixture,
    host: &DeliveryHost,
    implementation: Option<Value>,
    claimed: bool,
) -> Result<(), String> {
    let (pipeline, validate) = if claimed {
        ("task_claimed_pr_pipeline.yaml", "claim_validate")
    } else {
        ("task_pr_pipeline.yaml", "candidate_validate")
    };
    let implemented = implementation.is_some();
    let wt = json!({"job_run_id": RUN_ID, "workspace_path": fx.repo, "base_sha": fx.base_sha});
    let sb = json!({"base_sha": fx.base_sha, "base_ref": BASE, "rewritten": false});
    host.script_all(&rows_by_name! {
        "test_stub_worktree" => (wt);
        "test_stub_resume_candidate" => (json!({"implement": implemented, "repair": null}));
        "test_stub_implement" => (implementation.unwrap_or(Value::Null));
        "test_stub_commit" => (json!({"skipped_no_diff_expected": false}));
        "test_stub_sync_base" => (sb)
    });
    let shipped = shipped_job(pipeline);
    let step = |id: &str| {
        let mut found = shipped
            .steps
            .iter()
            .find(|st| st.id == id)
            .cloned()
            .unwrap_or_else(|| panic!("no `{id}`"));
        found.recovery_activity = None;
        if let JobV2StepBody::Loop { loop_ } = &mut found.body {
            for nested in &mut loop_.steps {
                nested.recovery_activity = None;
            }
        }
        found
    };
    let mut job = job_asset(json!([
        stub_step("worktree"),
        stub_step("resume_candidate")
    ]));
    job.steps.push(step("implement_bundle"));
    let mut commit = stub_step("commit");
    if implemented {
        commit["default_input"] = json!({"implementation": "{{ steps.implement_one.output }}"});
    }
    job.steps
        .extend(job_asset(json!([commit, stub_step("sync_base")])).steps);
    job.steps.push(step("validate"));
    let catalog = det_catalog(&[
        ("agent_implement", "test_stub_implement"),
        (validate, validate),
    ]);
    resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
    run_job(host, &job)
}

/// The shipped `task_pr_pipeline` failure hook, run after its `worktree` step fails: the engine
/// dispatches the hook with the run's checkpoints so far, which hold no `worktree` entry.
pub(super) fn run_shipped_worktree_failure(host: &DeliveryHost) -> Result<(), String> {
    let shipped = shipped_job("task_pr_pipeline.yaml");
    let mut job = job_asset(json!([stub_step("worktree")]));
    job.failure_activity = shipped.failure_activity.clone();
    let cat = activity_catalog(&["pr_failure_handoff"]);
    resolve_job_catalog_refs_for_execution(&mut job, &cat).unwrap();
    run_job(host, &job)
}

/// Run `candidate_validate` after scripted `worktree` and `sync_base` stubs, with a stub recovery
/// activity that records its input and recovers nothing.
pub(super) fn run_validate_with_stub_recovery(
    fx: &Fixture,
    host: &DeliveryHost,
) -> Result<(), String> {
    let wt = json!({"job_run_id": RUN_ID, "workspace_path": fx.repo, "base_sha": fx.base_sha});
    let sb = json!({"base_sha": fx.base_sha, "base_ref": BASE, "rewritten": false});
    host.script_all(&rows_by_name! {
        "test_stub_worktree" => (wt);
        "test_stub_sync_base" => (sb);
        "test_stub_recovery" => (json!({"recovered": false}))
    });
    let val_step = json!({
        "id": "validate", "recovery_activity": "test_recovery",
        "spec": {"type": "deterministic", "action": "candidate_validate", "config": {}},
    });
    let mut job = job_asset(json!([
        stub_step("worktree"),
        stub_step("sync_base"),
        val_step
    ]));
    let cat = det_catalog(&[
        ("candidate_validate", "candidate_validate"),
        ("test_recovery", "test_stub_recovery"),
    ]);
    resolve_job_catalog_refs_for_execution(&mut job, &cat).unwrap();
    run_job(host, &job)
}

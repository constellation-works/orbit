//! Public recovery of reviewer-modified sources and refusal of forged provenance.

use orbit_core::app::task;

use super::published_owner::{checkpoint, next, requeue};
use super::*;

fn before_pr_reviewer_publication_preserves_the_pr() {
    reviewer_publication_preserves_the_pr(false);
}

fn before_landing_reviewer_publication_preserves_the_pr() {
    reviewer_publication_preserves_the_pr(true);
}

fn reviewer_publication_preserves_the_pr(landing: bool) {
    let mut f = Fixture::with_policy(if landing {
        "before-landing"
    } else {
        "before-pr"
    });
    f.publish_review(landing);
    repair_reviewed_publication(f, landing);
}

/// Inspect and submit source repair of `f`'s published reviewer correction,
/// then resume it on the same pull request at the reviewed head.
fn repair_reviewed_publication(f: Fixture, landing: bool) {
    let binding = f.inspect();
    assert_eq!(binding["head_sha"], f.head);
    assert_eq!(binding["pull_request"], "17");
    assert!(
        orbit_core::app::run::submit_resume_run(
            &f.runtime,
            &f.source.run_id,
            Some("operator"),
            None
        )
        .is_err()
    );
    let result = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.submit(binding),
    )
    .unwrap();
    let id = result["run_id"].as_str().unwrap();
    f.wait(id);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task)
            .unwrap()
            .github_pr_number(),
        Some("17")
    );
    assert_eq!(git(&f.repo, &["rev-parse", &f.branch]), f.head);
    f.start_actions(id);
    let setup = f.action(
        "worktree_setup",
        json!({"job_run_id":id,"task_ids":[f.task],"base":"main","base_sync":"remote"}),
    );
    let checkout = PathBuf::from(setup["workspace_path"].as_str().unwrap());
    let before_branch = git(&checkout, &["branch", "--show-current"]);
    let mut changed = f.state.clone();
    let settle = if landing {
        "landing_review_gate_settle"
    } else {
        "review_gate_settle"
    };
    changed.pipeline[settle]["reviewed_head_sha"] = json!(f.base);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &changed).unwrap();
    let error = execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&f.runtime),
        "candidate_resume",
        &json!({}),
        &json!({"job_run_id":id,"task_ids":[f.task],"workspace_path":checkout,"base_sha":setup["base_sha"]}),
        false, &HashMap::new(), None).unwrap_err();
    assert!(
        error
            .to_string()
            .contains("changed before source application"),
        "{error}"
    );
    assert_eq!(git(&checkout, &["branch", "--show-current"]), before_branch);
    assert_eq!(
        std::fs::read_to_string(checkout.join("source.txt")).unwrap(),
        "base\n"
    );
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &f.state).unwrap();
    let resumed = f.action("candidate_resume", json!({"job_run_id":id,"task_ids":[f.task],"workspace_path":checkout,"base_sha":setup["base_sha"]}));
    assert_eq!(resumed["reused_head_sha"], f.head);
    assert_eq!(resumed["reused_branch"], f.branch);
    assert_eq!(resumed["prior_pull_request"], "17");
    assert_eq!(
        std::fs::read_to_string(checkout.join("review.txt")).unwrap(),
        "reviewer correction\n"
    );
    f.assert_original();
}

crate::scenario_table!(
    before_pr_reviewer_source,
    before_pr_reviewer_publication_preserves_the_pr
);

crate::scenario_table!(
    before_landing_reviewer_source,
    before_landing_reviewer_publication_preserves_the_pr
);

/// [ORB-35393] A before-landing reviewer correction in a workspace that
/// requires no local command. The host's revalidation runs nothing, so it
/// claims no pass, but it records the head, branch and reviewer attribution it
/// observed. Source repair binds that native record, and the historical record
/// that named neither head nor branch, to the settled correction, its
/// publication and its pull request, and refuses every disagreement.
fn unvalidated_landing_correction_is_repaired_on_its_pr() {
    let mut f = Fixture::with_policy("before-landing");
    f.require_commands("[]");
    f.publish_review(true);
    let native = &f.state.pipeline["landing_review_validate"];
    assert_eq!(native["decision"], "skipped_no_required_commands");
    assert_eq!(native["commands"], json!([]));
    assert_eq!(native["validation"], json!([]));
    assert_eq!(native["tested_head"], f.head);
    assert_eq!(native["branch"], f.branch);
    assert_eq!(native["base_sha"], f.base);
    assert_eq!(native["owned_paths"], json!(["review.txt"]));
    let clean = f.state.clone();
    let clean_answer = std::fs::read_to_string(&f.answer).unwrap();
    let historical = |state: &mut orbit_types::workflow::PipelineState| {
        for key in ["tested_head", "branch", "base_sha"] {
            state.pipeline["landing_review_validate"]
                .as_object_mut()
                .unwrap()
                .remove(key);
        }
    };
    for shape in ["native", "historical"] {
        f.state = clean.clone();
        if shape == "historical" {
            historical(&mut f.state);
        }
        orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &f.state)
            .unwrap();
        let binding = f.inspect();
        assert_eq!(binding["head_sha"], f.head, "{shape}");
        assert_eq!(binding["branch"], f.branch, "{shape}");
        assert_eq!(binding["pull_request"], "17", "{shape}");
    }
    for case in [
        "owed_validation",
        "commands",
        "receipts",
        "head",
        "branch",
        "head_without_branch",
        "base",
        "no_attribution",
        "attribution",
        "historical_owed_validation",
        "historical_attribution",
        "historical_publication_head",
        "historical_publication_branch",
        "historical_pr_identity",
    ] {
        f.state = clean.clone();
        let case_name = case;
        let case = match case.strip_prefix("historical_") {
            Some(rest) => {
                historical(&mut f.state);
                rest
            }
            None => case,
        };
        let validation = &mut f.state.pipeline["landing_review_validate"];
        match case {
            "owed_validation" => f.require_commands("[\"true\"]"),
            "commands" => validation["commands"] = json!(["true"]),
            "receipts" => {
                validation["validation"] =
                    json!([{"path":"validation/x/0.json","sha256":"0".repeat(64)}]);
            }
            "head" => validation["tested_head"] = json!(f.base),
            "branch" => validation["branch"] = json!("foreign"),
            "head_without_branch" => {
                validation.as_object_mut().unwrap().remove("branch");
            }
            "base" => validation["base_sha"] = json!(f.head),
            "no_attribution" => {
                validation.as_object_mut().unwrap().remove("owned_paths");
            }
            "attribution" => validation["owned_paths"] = json!(["source.txt"]),
            "publication_head" => f.state.pipeline["landing_push"]["local_sha"] = json!(f.base),
            "publication_branch" => f.state.pipeline["landing_push"]["branch"] = json!("foreign"),
            "pr_identity" => {
                let mut answer: Value = serde_json::from_str(&clean_answer).unwrap();
                answer["number"] = json!(18);
                std::fs::write(&f.answer, answer.to_string()).unwrap();
            }
            _ => unreachable!(),
        }
        orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &f.state)
            .unwrap();
        let error = orbit_core::adapter::tool_execution::run_tool_as_human(
            &f.runtime,
            "orbit.workflow.run.resume",
            f.request("inspect"),
        )
        .expect_err(case_name)
        .to_string();
        assert!(
            error.contains("source repair refused"),
            "{case_name}: {error}"
        );
        if !case.starts_with("publication_") && case != "pr_identity" {
            assert!(error.contains("ran no command"), "{case_name}: {error}");
            assert!(!error.contains("passed"), "{case_name}: {error}");
        }
        if case == "owed_validation" {
            f.require_commands("[]");
        }
        std::fs::write(&f.answer, &clean_answer).unwrap();
    }
    f.state = clean;
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &f.state).unwrap();
    repair_reviewed_publication(f, true);
}

crate::scenario_table!(
    unvalidated_landing_reviewer_source,
    unvalidated_landing_correction_is_repaired_on_its_pr
);

fn tampered_reviewer_publications_refuse_before_reservation() {
    for landing in [false, true] {
        let mut f = Fixture::with_policy(if landing {
            "before-landing"
        } else {
            "before-pr"
        });
        f.publish_review(landing);
        let binding = f.inspect();
        let clean = f.state.clone();
        let job_path = f
            ._root
            .path()
            .join("global/resources/jobs/task_pr_pipeline.yaml");
        let job_text = std::fs::read_to_string(&job_path).unwrap();
        let clean_job: Value = serde_yaml::from_str(&job_text).unwrap();
        let clean_answer = std::fs::read_to_string(&f.answer).unwrap();
        let settle = if landing {
            "landing_review_gate_settle"
        } else {
            "review_gate_settle"
        };
        let validate = if landing {
            "landing_review_validate"
        } else {
            "review_validate"
        };
        let publication = if landing { "landing_push" } else { "push" };
        for case in [
            "missing_review",
            "failed_review",
            "review_copy",
            "review_host",
            "review_head",
            "review_base",
            "review_implementation",
            "review_fixed",
            "review_verdict",
            "missing_validation",
            "failed_validation",
            "validation_copy",
            "validation_head",
            "validation_branch",
            "validation_decision",
            "ownership_binding",
            "missing_publication",
            "failed_publication",
            "publication_copy",
            "publication_head",
            "publication_branch",
            "publication_lease",
            "pr_identity",
            "lease_binding",
            "pr_binding",
        ] {
            if !landing && matches!(case, "lease_binding" | "pr_binding") {
                continue;
            }
            f.state = clean.clone();
            let mut job = clean_job.clone();
            let index = |id: &str| {
                job["spec"]["steps"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .position(|step| step["id"] == id)
                    .unwrap() as u32
            };
            let (step, key, value) = match case {
                "missing_review" | "failed_review" | "review_copy" | "review_host" => {
                    (settle, "", Value::Null)
                }
                "review_head" => (settle, "reviewed_head_sha", json!(f.base)),
                "review_base" => (settle, "reviewed_base_sha", json!(f.head)),
                "review_implementation" => (settle, "implementation_head_sha", json!(f.base)),
                "review_fixed" => (settle, "reviewer_fixed", json!(false)),
                "review_verdict" => (settle, "gate", json!("rejected")),
                "missing_validation" | "failed_validation" | "validation_copy"
                | "ownership_binding" => (validate, "", Value::Null),
                "validation_head" => (validate, "tested_head", json!(f.base)),
                "validation_branch" => (validate, "branch", json!("foreign")),
                "validation_decision" => (validate, "decision", json!("failed")),
                "publication_head" => (publication, "local_sha", json!(f.base)),
                "publication_branch" => (publication, "branch", json!("foreign")),
                "publication_lease" => (publication, "remote_sha_before", json!(f.base)),
                _ => (publication, "", Value::Null),
            };
            let index = index(step);
            if case.starts_with("missing_") {
                f.state.pipeline.as_object_mut().unwrap().remove(step);
            } else if case.starts_with("failed_") {
                f.state.step_states.insert(index, JobRunState::Failed);
            } else if case.ends_with("_copy") {
                f.state
                    .step_outputs
                    .insert(index, json!({"foreign":"output"}));
            } else if case == "review_host" {
                job["spec"]["steps"][index as usize]["target"] = json!("activity:git_push");
            } else if case == "ownership_binding" {
                job["spec"]["steps"][index as usize]["default_input"]["ownership_base_sha"] =
                    json!(f.base);
            } else if matches!(case, "lease_binding" | "pr_binding") {
                let key = if case == "lease_binding" {
                    "lease_remote_sha"
                } else {
                    "pr_number"
                };
                job["spec"]["steps"][index as usize]["default_input"][key] = json!("foreign");
            } else if case == "pr_identity" {
                let mut answer: Value = serde_json::from_str(&clean_answer).unwrap();
                answer["number"] = json!(18);
                std::fs::write(&f.answer, answer.to_string()).unwrap();
            } else {
                f.state.pipeline[step][key] = value;
            }
            orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &f.state)
                .unwrap();
            std::fs::write(&job_path, serde_yaml::to_string(&job).unwrap()).unwrap();
            for (action, input) in [
                ("inspect", f.request("inspect")),
                ("submit", f.submit(binding.clone())),
            ] {
                let error = orbit_core::adapter::tool_execution::run_tool_as_human(
                    &f.runtime,
                    "orbit.workflow.run.resume",
                    input,
                )
                .expect_err(&format!("landing={landing}, {case}, action={action}"));
                assert!(
                    error.to_string().contains("source repair refused"),
                    "landing={landing}, {case}, action={action}: {error}"
                );
            }
            assert!(
                !task::get_task_history(f.runtime.stored(), &f.task)
                    .unwrap()
                    .iter()
                    .any(|entry| entry.event == "source_repair_reserved"),
                "{case} must not reserve authority"
            );
            assert_eq!(
                task::get_task(f.runtime.stored(), &f.task).unwrap().status,
                TaskStatus::Review
            );
            assert_eq!(git(&f.repo, &["rev-parse", &f.branch]), f.head);
            std::fs::write(&f.answer, &clean_answer).unwrap();
        }
    }
}

crate::scenario_table!(
    reviewer_publication_tampering,
    tampered_reviewer_publications_refuse_before_reservation
);

/// Admit the next owner attempt as the task's automation does, then run its
/// worktree setup. Returns the attempt's run id and setup output.
fn owner_attempt(f: &Fixture) -> (String, Value) {
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
    let (run, setup) = next(f);
    (run.run_id, setup)
}

/// The `candidate_resume` step of that attempt, resuming the published
/// owner candidate it names as its predecessor.
fn owner_resume(
    f: &Fixture,
    run_id: &str,
    setup: &Value,
) -> Result<Value, orbit_common::OrbitError> {
    execute_deterministic_action(
        &orbit_core::test_support::EngineHost::new(&f.runtime),
        "candidate_resume",
        &json!({}),
        &json!({
            "job_run_id": run_id,
            "task_ids": [f.task],
            "workspace_path": setup["workspace_path"],
            "base_sha": setup["base_sha"],
            "prior_job_run_id": setup["prior_job_run_id"],
        }),
        false,
        &HashMap::new(),
        None,
    )
}

/// [ORB-29909] A pushed head that is not the reviewed head is an operator
/// decision, not a failed run: the owner's resume holds the run with the
/// source-repair decision and still refuses to resume the pushed head.
fn unreviewed_pushed_head_holds_the_owner_resume() {
    let mut f = Fixture::with_policy("before-pr");
    f.publish_review(false);
    // The owner's resume adopts only a requeued publication with a unique binding.
    requeue(&mut f);
    let job_path = f
        ._root
        .path()
        .join("global/resources/jobs/task_pr_pipeline.yaml");
    let job: Value = serde_yaml::from_str(&std::fs::read_to_string(&job_path).unwrap()).unwrap();
    let push = job["spec"]["steps"]
        .as_array()
        .unwrap()
        .iter()
        .position(|step| step["id"] == "push")
        .unwrap() as u32;
    let state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    let implementation = state.pipeline["review_gate_settle"]["implementation_head_sha"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(implementation, f.head);
    // The push checkpoint names the pre-review implementation, not the reviewed head.
    let mut output = state.pipeline["push"].clone();
    output["local_sha"] = json!(implementation);
    checkpoint(&f, &f.source.run_id, push, "push", output);
    let (run_id, setup) = owner_attempt(&f);
    let error = owner_resume(&f, &run_id, &setup)
        .expect_err("a pushed head that is not the reviewed head must not resume");
    match error {
        orbit_common::OrbitError::DeliveryRefused {
            refusal, message, ..
        } => {
            assert_eq!(
                refusal,
                orbit_types::workflow::DeliveryRefusal::SourceRepairDecision,
                "{message}"
            );
            assert!(
                message.contains("initial publication lacks authenticated review provenance"),
                "{message}"
            );
        }
        other => panic!("expected a held source-repair decision, got {other}"),
    }
    assert_eq!(git(&f.repo, &["rev-parse", &f.branch]), f.head);
}

/// [ORB-29909] A pushed head equal to the reviewed head still resumes at it.
fn reviewed_pushed_head_resumes_at_the_reviewed_head() {
    let mut f = Fixture::with_policy("before-pr");
    f.publish_review(false);
    requeue(&mut f);
    let (run_id, setup) = owner_attempt(&f);
    let resumed = owner_resume(&f, &run_id, &setup).unwrap();
    assert_eq!(resumed["outcome"], "resumed_carried", "{resumed}");
    assert_eq!(resumed["implement"], false, "{resumed}");
    assert_eq!(resumed["reused_branch"], f.branch, "{resumed}");
    assert_eq!(resumed["reused_head_sha"], f.head, "{resumed}");
}

crate::scenario_table!(
    reviewer_publication_provenance,
    unreviewed_pushed_head_holds_the_owner_resume,
    reviewed_pushed_head_resumes_at_the_reviewed_head
);

fn light_validation_binds_the_reviewed_commit() {
    let mut f = Fixture::with_policy("before-landing");
    f.require_commands(
        r#"["true"]
light_delivery_paths = ["source.txt", "review.txt"]"#,
    );
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        task::TaskUpdateParams {
            tags: Some(vec!["skip-validation".into()]),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
    let implementation = f.head.clone();
    f.publish_review(true);
    let output = f.action(
        "candidate_validate",
        json!({"job_run_id":f.source.run_id,
        "completed_task_ids":[f.task], "workspace_path":f.repo, "base_sha":f.base,
        "ownership_base_sha":implementation}),
    );
    assert_eq!(output["decision"], "skipped_light_delivery", "{output}");
    let clean = f.state.clone();
    for field in ["tested_head", "branch", "base_sha", "note"] {
        f.state = clean.clone();
        f.state.pipeline["landing_review_validate"] = output.clone();
        f.state.pipeline["landing_review_validate"][field] = json!(implementation);
        orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &f.state)
            .unwrap();
        assert!(
            orbit_core::adapter::tool_execution::run_tool_as_human(
                &f.runtime,
                "orbit.workflow.run.resume",
                f.request("inspect")
            )
            .is_err(),
            "accepted mismatched {field}"
        );
    }
    f.state.pipeline["landing_review_validate"] = output;
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &f.state).unwrap();
    assert_eq!(f.inspect()["head_sha"], f.head);
}

crate::scenario_table!(
    light_reviewer_source,
    light_validation_binds_the_reviewed_commit
);

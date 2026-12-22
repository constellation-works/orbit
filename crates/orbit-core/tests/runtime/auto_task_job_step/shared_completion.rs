//! Compatible jobs share a child without sharing their durable obligations.

use chrono::{Duration, Utc};
use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_core::runtime::Run;
use orbit_core::runtime::scripts::ScriptGrantOptions;
use orbit_engine::Recovery;
use orbit_engine::{
    AutoTaskAdmission, AutoTaskStepRequest, ScriptStepEnd, ScriptStepOutputs, ScriptStepRan,
    ScriptStepRequest, ScriptStepRun,
};
use orbit_types::task::{TaskArtifact, TaskStatus};
use orbit_types::workflow::activity_job::ScriptExecutionRecord;
use orbit_types::workflow::{
    AUTO_TASK_CHECKPOINT_VERSION, AutoTaskCompletionContract, AutoTaskDefinition,
    AutoTaskRunCheckpoint, AutoTaskStepRecord, AutoTaskStepStatus, JobRunState, PipelineState,
};
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

pub(super) const TARGET: &str = "full-qa-sweep";

/// A one-step readiness job whose `qa` step requires the fixture contract.
pub(super) const QA_STEP: &str = concat!(
    "    - id: qa\n",
    "      target: auto-task:full-qa-sweep\n",
    "      require_result: release-readiness/v1\n",
);

/// A repository at one integration revision, and `full-qa-sweep` declaring
/// `release-readiness/v1` with a granted adapter script.
pub(super) struct ContractFixture {
    pub(super) runtime: Run,
    pub(super) revision: String,
    pub(super) definition: AutoTaskDefinition,
    pub(super) definition_path: std::path::PathBuf,
    pub(super) definition_yaml: String,
    pub(super) adapter_digest: String,
}

impl ContractFixture {
    pub(super) fn new() -> Self {
        let runtime = orbit_core::composition::in_memory().unwrap();
        git(&runtime, &["init", "-q"]);
        let branch = format!("refs/heads/{}", runtime.base().workflow_base_branch());
        git(&runtime, &["symbolic-ref", "HEAD", &branch]);
        let revision = commit(&runtime, "Fixture revision");

        super::add_auto_task(&runtime, TARGET);
        let mut definition = orbit_core::app::auto_task::auto_task_show(runtime.base(), TARGET)
            .unwrap()
            .unwrap();
        definition.completion = Some(AutoTaskCompletionContract {
            contract: "release-readiness/v1".into(),
            adapter: "accept-evidence".into(),
            form: "fixture/v1".into(),
            evidence_artifact: "evidence.json".into(),
            max_age_minutes: 60,
            read_task_tags: Vec::new(),
            evidence_instructions: None,
        });
        let definition_path = orbit_automation::auto_tasks::loader::definition_path(
            &runtime.base().paths().local_dir,
            TARGET,
        );
        let definition_yaml = serde_yaml::to_string(&definition).unwrap();
        std::fs::write(&definition_path, &definition_yaml).unwrap();
        let repo = &runtime.base().paths().repo_root;
        let scripts = repo.join(".orbit/resources/scripts");
        std::fs::create_dir_all(&scripts).unwrap();
        std::fs::write(
            scripts.join("accept-evidence.yaml"),
            "schemaVersion: 1\nkind: Script\nmetadata: { name: accept-evidence }\nspec:\n  entry: accept-evidence.py\n  interpreter: [python3]\n",
        )
        .unwrap();
        std::fs::write(
            repo.join("accept-evidence.py"),
            "import json, sys\nv = json.load(sys.stdin)\nprint(json.dumps(dict(schema_version=1, contract=v['contract'], form=v['form'], task_id=v['trusted']['task_id'], source_revision=v['trusted']['source_revision'], status='passed')))\n",
        )
        .unwrap();
        runtime
            .stored()
            .grant_script("accept-evidence", &ScriptGrantOptions::default())
            .unwrap();
        let adapter_digest = runtime
            .stored()
            .script_status("accept-evidence")
            .unwrap()
            .unwrap()
            .grant
            .unwrap()
            .digest;
        Self {
            runtime,
            revision,
            definition,
            definition_path,
            definition_yaml,
            adapter_digest,
        }
    }

    /// A substitute adapter process that passes the evidence it is shown,
    /// or answers `blocked` while `blocked` is set.
    pub(super) fn adapter(
        &self,
        blocked: Rc<Cell<bool>>,
    ) -> impl Fn(&ScriptStepRequest) -> ScriptStepRun + 'static {
        let adapter_digest = self.adapter_digest.clone();
        move |request| {
            assert_eq!(request.script, "accept-evidence");
            let input = &request.input;
            ScriptStepRun::Ran(Box::new(ScriptStepRan {
                end: ScriptStepEnd::Exited(0),
                stdout: serde_json::to_vec(&json!({
                    "schema_version": 1,
                    "contract": input["contract"],
                    "form": input["form"],
                    "task_id": input["trusted"]["task_id"],
                    "source_revision": input["trusted"]["source_revision"],
                    "status": if blocked.get() { "blocked" } else { "passed" },
                }))
                .unwrap(),
                stdout_over_cap: false,
                output_schema: serde_json::Value::Null,
                log: Vec::new(),
                record: ScriptExecutionRecord {
                    digest: adapter_digest.clone(),
                    ..Default::default()
                },
                outputs: ScriptStepOutputs::None,
            }))
        }
    }
}

pub(super) fn git(runtime: &Run, args: &[&str]) -> String {
    let output = crate::git_test_support::run(&runtime.base().paths().repo_root, args).unwrap();
    assert!(output.success, "git {args:?}: {}", output.stderr);
    output.stdout.trim().to_string()
}

pub(super) fn commit(runtime: &Run, message: &str) -> String {
    git(
        runtime,
        &[
            "-c",
            "user.name=qa",
            "-c",
            "user.email=qa@example.com",
            "commit",
            "--allow-empty",
            "-qm",
            message,
        ],
    );
    git(runtime, &["rev-parse", "HEAD"])
}

/// Admit a running execution of a job with `steps`, pinned to `revision`.
pub(super) fn admit_run(runtime: &Run, name: &str, revision: &str, steps: &str) -> String {
    let now = Utc::now();
    let yaml = format!(
        "schemaVersion: 3\nkind: Job\nmetadata: {{ name: {name} }}\nspec:\n  state: enabled\n  expire_when: \"now >= job.started_at + duration('24h')\"\n  steps:\n{steps}"
    );
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
    );
    let run = jobs
        .insert_job_run(name, 1, now, Some(json!({})), None)
        .unwrap();
    jobs.mark_job_run_running(&run.run_id, now, std::process::id())
        .unwrap();
    let mut state = PipelineState::new(run.run_id.clone(), name.into(), json!({}));
    state.auto_task = Some(AutoTaskRunCheckpoint {
        version: AUTO_TASK_CHECKPOINT_VERSION,
        frozen_job: yaml,
        frozen_targets: Default::default(),
        started_at: now,
        source_revision: Some(revision.into()),
        expires_at: now + Duration::hours(24),
        steps: Default::default(),
        branches: Default::default(),
        parked: None,
    });
    jobs.write_run_state(&run.run_id, &state).unwrap();
    run.run_id
}

/// Activate and reserve `step` as the engine does before admission.
pub(super) fn reserve_step(
    runtime: &Run,
    run: &str,
    step: &str,
    auto_task: &str,
) -> AutoTaskStepRecord {
    let now = Utc::now();
    let observation = observe_step(runtime, run, step, auto_task);
    assert_eq!(observation.definition_hold, None, "{run} {step}");
    let record = AutoTaskStepRecord {
        auto_task: auto_task.into(),
        activated_at: now,
        action_key: observation.action_key,
        input_digest: observation.input_digest,
        status: AutoTaskStepStatus::Waiting,
        reserved_at: Some(now),
        task_id: None,
        minted: false,
        receipt: None,
        settled_at: None,
        diagnostic: None,
    };
    Recovery::checkpoint_auto_task_step(
        &orbit_core::test_support::EngineHost::new(runtime),
        run,
        step,
        &record,
    )
    .unwrap();
    record
}

fn reserve(runtime: &Run, name: &str, revision: &str) -> (String, AutoTaskStepRecord) {
    let run = admit_run(runtime, name, revision, QA_STEP);
    let record = reserve_step(runtime, &run, "qa", TARGET);
    (run, record)
}

pub(super) fn observe_step(
    runtime: &Run,
    run: &str,
    step: &str,
    auto_task: &str,
) -> orbit_engine::AutoTaskObservation {
    Recovery::observe_auto_task_step(
        &orbit_core::test_support::EngineHost::new(runtime),
        run,
        &AutoTaskStepRequest {
            step_id: step.into(),
            auto_task: auto_task.into(),
        },
    )
    .unwrap()
}

fn observe(runtime: &Run, run: &str) -> orbit_engine::AutoTaskObservation {
    observe_step(runtime, run, "qa", TARGET)
}

/// Complete `child` the way a worker does: a run that carried it, its
/// evidence bound to `run`'s frozen definition and pinned revision, then done.
pub(super) fn complete_with_evidence(
    runtime: &Run,
    child: &str,
    run: &str,
    revision: &str,
) -> String {
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
    );
    let execution = jobs
        .insert_job_run(
            "execute-child",
            1,
            Utc::now(),
            Some(json!({"task_id": child})),
            None,
        )
        .unwrap();
    jobs.mark_job_run_running(&execution.run_id, Utc::now(), std::process::id())
        .unwrap();
    jobs.finalize_job_run(&execution.run_id, JobRunState::Success, Utc::now(), None)
        .unwrap();
    let state = orbit_core::app::run::read_run_state(runtime.stored(), run)
        .unwrap()
        .unwrap();
    let digest = &state.auto_task.unwrap().frozen_targets[TARGET].digest;
    let report = "{\"findings\": []}";
    let candidate = json!({
        "schema_version": 1,
        "contract": "release-readiness/v1",
        "binding": {
            "workspace_id": runtime.base().workspace_id().unwrap(),
            "definition": TARGET,
            "definition_digest": digest,
            "task_id": child,
            "run_id": execution.run_id,
            "source_revision": revision,
        },
        "artifacts": [{
            "path": "report.json",
            "sha256": orbit_common::security::release::sha256_hex(report.as_bytes())
        }],
    });
    task::force_update_task_with_identity(
        runtime,
        child,
        TaskUpdateParams {
            job_run_id: Some(Some(execution.run_id.clone())),
            upsert_artifacts: vec![
                TaskArtifact::from_text("report.json", report),
                TaskArtifact::from_text("evidence.json", candidate.to_string()),
            ],
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    task::force_update_task_with_identity(
        runtime,
        child,
        TaskUpdateParams {
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    execution.run_id
}

fn compatible_jobs_accept_one_child_and_reject_other_inputs() {
    let fixture = ContractFixture::new();
    let adapter = fixture.adapter(Rc::default());
    let ContractFixture {
        runtime,
        revision,
        mut definition,
        definition_path,
        definition_yaml,
        ..
    } = fixture;
    let mut consumers = Vec::new();
    for (name, expected_minted) in [("first-readiness", true), ("second-readiness", false)] {
        let (run, mut record) = reserve(&runtime, name, &revision);
        let AutoTaskAdmission::Bound { task_id, minted } = Recovery::admit_auto_task_step(
            &orbit_core::test_support::EngineHost::new(&runtime),
            &run,
            "qa",
        )
        .unwrap() else {
            panic!("compatible job {name} must bind")
        };
        assert_eq!(minted, expected_minted);
        record.task_id = Some(task_id);
        record.minted = minted;
        record.status = AutoTaskStepStatus::Queued;
        Recovery::checkpoint_auto_task_step(
            &orbit_core::test_support::EngineHost::new(&runtime),
            &run,
            "qa",
            &record,
        )
        .unwrap();
        consumers.push((run, record));
    }
    assert_ne!(consumers[0].1.action_key, consumers[1].1.action_key);
    assert_eq!(consumers[0].1.input_digest, consumers[1].1.input_digest);
    assert_eq!(consumers[0].1.task_id, consumers[1].1.task_id);
    let child = consumers[0].1.task_id.clone().unwrap();

    // Different definitions and current source revisions cannot bind this open child.
    definition.description.push_str(" changed");
    std::fs::write(
        &definition_path,
        serde_yaml::to_string(&definition).unwrap(),
    )
    .unwrap();
    let (different_definition, _) = reserve(&runtime, "different-definition", &revision);
    assert!(matches!(
        Recovery::admit_auto_task_step(
            &orbit_core::test_support::EngineHost::new(&runtime),
            &different_definition,
            "qa"
        )
        .unwrap(),
        AutoTaskAdmission::Held(_)
    ));
    std::fs::write(&definition_path, definition_yaml).unwrap();
    let next_revision = commit(&runtime, "Next fixture revision");
    let (different_source, _) = reserve(&runtime, "different-source", &next_revision);
    assert!(matches!(
        Recovery::admit_auto_task_step(
            &orbit_core::test_support::EngineHost::new(&runtime),
            &different_source,
            "qa"
        )
        .unwrap(),
        AutoTaskAdmission::Held(_)
    ));
    let branch = format!("refs/heads/{}", runtime.base().workflow_base_branch());
    git(&runtime, &["update-ref", &branch, &revision]);
    assert_eq!(task::list_tasks(runtime.stored()).unwrap().len(), 1);

    let execution = complete_with_evidence(&runtime, &child, &consumers[0].0, &revision);
    orbit_core::test_support::with_completion_adapter_run(adapter, || {
        // Replaying a compatible digest into a binding still cannot override
        // a consumer's different frozen definition or pinned source.
        for run in [&different_definition, &different_source] {
            let mut record = observe(&runtime, run).record.unwrap();
            record.task_id = Some(child.clone());
            record.input_digest = consumers[0].1.input_digest.clone();
            Recovery::checkpoint_auto_task_step(
                &orbit_core::test_support::EngineHost::new(&runtime),
                run,
                "qa",
                &record,
            )
            .unwrap();
            let observation = observe(&runtime, run);
            assert!(observation.result_hold.is_some(), "{run}: {observation:?}");
            assert!(observation.receipt.unwrap().result.is_none());
        }
        for (run, mut record) in consumers {
            let observation = observe(&runtime, &run);
            assert_eq!(observation.definition_hold, None);
            assert_eq!(observation.result_hold, None, "{run}: {observation:?}");
            let receipt = observation.receipt.unwrap();
            let result = receipt
                .result
                .as_ref()
                .expect("each consumer accepts the shared completion");
            assert_eq!(result.task_id, child);
            assert_eq!(result.run_id, execution);
            assert_eq!(result.revision, revision);
            assert_eq!(
                result.status,
                orbit_types::workflow::AutoTaskResultStatus::Passed
            );
            record.receipt = Some(receipt);
            record.status = AutoTaskStepStatus::Done;
            record.settled_at = Some(Utc::now());
            Recovery::checkpoint_auto_task_step(
                &orbit_core::test_support::EngineHost::new(&runtime),
                &run,
                "qa",
                &record,
            )
            .unwrap();
        }
    });
    assert_eq!(
        task::list_tasks(runtime.stored()).unwrap().len(),
        1,
        "acceptance never remints"
    );
}

fn security_review_receives_trusted_survey_and_baseline_across_candidate_advance() {
    let mut fixture = ContractFixture::new();
    fixture.definition.completion.as_mut().unwrap().form = "security-review".into();
    std::fs::write(
        &fixture.definition_path,
        serde_yaml::to_string(&fixture.definition).unwrap(),
    )
    .unwrap();
    let runtime = &fixture.runtime;
    let tag_rev = fixture.revision.clone();
    git(runtime, &["tag", "v0.1.0", &tag_rev]);
    let manual_landing = commit(runtime, "Manual hotfix landing");
    let security_fix = commit(runtime, "Security fix before candidate");

    let captured: Rc<std::cell::RefCell<Vec<serde_json::Value>>> = Rc::default();
    let adapter_digest = fixture.adapter_digest.clone();
    let captured_ref = Rc::clone(&captured);
    let adapter = move |request: &ScriptStepRequest| {
        captured_ref.borrow_mut().push(request.input.clone());
        let input = &request.input;
        ScriptStepRun::Ran(Box::new(ScriptStepRan {
            end: ScriptStepEnd::Exited(0),
            stdout: serde_json::to_vec(&json!({
                "schema_version": 1,
                "contract": input["contract"],
                "form": input["form"],
                "task_id": input["trusted"]["task_id"],
                "source_revision": input["trusted"]["source_revision"],
                "status": "passed",
            }))
            .unwrap(),
            stdout_over_cap: false,
            output_schema: serde_json::Value::Null,
            log: Vec::new(),
            record: ScriptExecutionRecord {
                digest: adapter_digest.clone(),
                ..Default::default()
            },
            outputs: ScriptStepOutputs::None,
        }))
    };

    const REUSE_SEC: &str = concat!(
        "    - id: qa\n",
        "      target: auto-task:full-qa-sweep\n",
        "      require_result: release-readiness/v1\n",
        "      reuse_when: \"result.status == 'passed'\"\n",
    );

    orbit_core::test_support::with_completion_adapter_run(adapter, || {
        // First candidate at `security_fix`: no prior accepted security baseline yet.
        let run1 = admit_run(runtime, "sec-run-1", &security_fix, REUSE_SEC);
        let mut rec1 = reserve_step(runtime, &run1, "qa", TARGET);
        let AutoTaskAdmission::Bound {
            task_id: child1,
            minted: true,
        } = Recovery::admit_auto_task_step(
            &orbit_core::test_support::EngineHost::new(runtime),
            &run1,
            "qa",
        )
        .unwrap()
        else {
            panic!("first security review must mint")
        };
        rec1.task_id = Some(child1.clone());
        rec1.minted = true;
        rec1.status = AutoTaskStepStatus::Queued;
        Recovery::checkpoint_auto_task_step(
            &orbit_core::test_support::EngineHost::new(runtime),
            &run1,
            "qa",
            &rec1,
        )
        .unwrap();
        complete_with_evidence(runtime, &child1, &run1, &security_fix);
        let receipt1 = observe(runtime, &run1).receipt.unwrap();
        assert!(receipt1.result.is_some(), "{receipt1:?}");
        rec1.receipt = Some(receipt1);
        rec1.status = AutoTaskStepStatus::Done;
        rec1.settled_at = Some(Utc::now());
        Recovery::checkpoint_auto_task_step(
            &orbit_core::test_support::EngineHost::new(runtime),
            &run1,
            "qa",
            &rec1,
        )
        .unwrap();

        let first_input = captured.borrow()[0].clone();
        assert_eq!(
            first_input["trusted"]["release_survey"]["latest_tag"],
            "v0.1.0"
        );
        assert_eq!(
            first_input["trusted"]["release_survey"]["latest_tag_revision"],
            tag_rev
        );
        assert_eq!(
            first_input["trusted"]["release_survey"]["head"],
            security_fix
        );
        assert_eq!(
            first_input["trusted"]["release_survey"]["commits"],
            json!([manual_landing, security_fix])
        );
        assert_eq!(
            first_input["trusted"]["security_baseline"],
            serde_json::Value::Null
        );

        // Candidate advances with another commit: reuse refuses the prior verdict
        // and the fresh review sees the accepted baseline and exact delta commit.
        let candidate_advance = commit(runtime, "Post-review manual landing");
        let run2 = admit_run(runtime, "sec-run-2", &candidate_advance, REUSE_SEC);
        let mut rec2 = reserve_step(runtime, &run2, "qa", TARGET);
        let AutoTaskAdmission::Bound {
            task_id: child2,
            minted: true,
        } = Recovery::admit_auto_task_step(
            &orbit_core::test_support::EngineHost::new(runtime),
            &run2,
            "qa",
        )
        .unwrap()
        else {
            panic!("candidate advance must invalidate prior verdict and mint fresh review")
        };
        assert_ne!(child2, child1);
        rec2.task_id = Some(child2.clone());
        rec2.minted = true;
        rec2.status = AutoTaskStepStatus::Queued;
        Recovery::checkpoint_auto_task_step(
            &orbit_core::test_support::EngineHost::new(runtime),
            &run2,
            "qa",
            &rec2,
        )
        .unwrap();
        complete_with_evidence(runtime, &child2, &run2, &candidate_advance);
        let obs2 = observe(runtime, &run2);
        assert!(obs2.receipt.unwrap().result.is_some());

        let second_input = captured.borrow()[1].clone();
        assert_eq!(
            second_input["trusted"]["release_survey"]["commits"],
            json!([manual_landing, security_fix, candidate_advance])
        );
        assert_eq!(
            second_input["trusted"]["security_baseline"],
            json!({
                "kind": "accepted_review",
                "revision": security_fix,
                "task_id": child1,
                "related": true,
                "commits": [candidate_advance],
            })
        );

        // Divergent / rebased history makes the prior accepted baseline unrelated.
        let branch = format!("refs/heads/{}", runtime.base().workflow_base_branch());
        git(runtime, &["checkout", "-q", &tag_rev]);
        let rebased_head = commit(runtime, "Rebased candidate");
        git(runtime, &["update-ref", &branch, &rebased_head]);
        let run3 = admit_run(runtime, "sec-run-3", &rebased_head, REUSE_SEC);
        let mut rec3 = reserve_step(runtime, &run3, "qa", TARGET);
        let AutoTaskAdmission::Bound {
            task_id: child3,
            minted: true,
        } = Recovery::admit_auto_task_step(
            &orbit_core::test_support::EngineHost::new(runtime),
            &run3,
            "qa",
        )
        .unwrap()
        else {
            panic!("rebased candidate must mint fresh review")
        };
        rec3.task_id = Some(child3.clone());
        rec3.minted = true;
        rec3.status = AutoTaskStepStatus::Queued;
        Recovery::checkpoint_auto_task_step(
            &orbit_core::test_support::EngineHost::new(runtime),
            &run3,
            "qa",
            &rec3,
        )
        .unwrap();
        complete_with_evidence(runtime, &child3, &run3, &rebased_head);
        let obs3 = observe(runtime, &run3);
        assert!(obs3.receipt.unwrap().result.is_some());

        let third_input = captured.borrow()[2].clone();
        assert_eq!(
            third_input["trusted"]["security_baseline"],
            json!({
                "kind": "accepted_review",
                "revision": security_fix,
                "task_id": child1,
                "related": false,
                "commits": [],
            })
        );
    });
}

crate::scenario_table!(
    shared_completion_scenarios,
    compatible_jobs_accept_one_child_and_reject_other_inputs,
    security_review_receives_trusted_survey_and_baseline_across_candidate_advance
);

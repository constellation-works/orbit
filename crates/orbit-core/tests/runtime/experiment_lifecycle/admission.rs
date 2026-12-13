//! Fresh admission authority is separate from immutable enrollment.

use orbit_core::app::experiment;
use orbit_core::app::task;
use orbit_types::workflow::JobRunState;

use super::*;

struct Fixture {
    _root: tempfile::TempDir,
    runtime: Run,
    job: std::path::PathBuf,
    experiment: String,
    task: String,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("home/.orbit");
        let workspace = root.path().join("repo/.orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            workspace.join("config.toml"),
            r#"
[workflow]
default_crew = "normal"
medium_complexity_crews = ["normal"]
[crews.normal]
provider = "codex"
model = "test"
[crews.treated]
provider = "codex"
model = "test"
[experiments]
enabled = true
"#,
        )
        .unwrap();
        let job = capture_job(root.path());
        let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
        let experiment = experiment::create_experiment(
            runtime.stored(),
            "admission-authority",
            ExperimentDefinitionInput {
                mode: Some("live".into()),
                arms: Some(json!([
                    {
                        "name":"control", "control":true, "weight":1,
                        "overlay":{"crew":{"pool":[{"crew":"treated","weight":1}]}}
                    },
                    {
                        "name":"treatment", "weight":1,
                        "overlay":{"crew":{"pool":[{"crew":"treated","weight":1}]}}
                    }
                ])),
                primary_metric: Some("total_tokens".into()),
                ..Default::default()
            },
            actor(),
        )
        .unwrap()
        .id;
        experiment::change_experiment(&runtime, &experiment, ExperimentChange::Start, actor())
            .unwrap();
        let task = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Fresh admission after experiment or operator changes".into(),
                complexity: TaskComplexity::Medium,
                task_type: Some(TaskType::Chore),
                status: Some(TaskStatus::Backlog),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        Self {
            _root: root,
            runtime,
            job,
            experiment,
            task,
        }
    }

    fn admit(&self, crew: Option<&str>) -> orbit_types::workflow::JobRun {
        let mut input = json!({"task_id":self.task});
        if let Some(crew) = crew {
            input["crew"] = json!(crew);
        }
        let submitted = orbit_core::app::run::submit_job_run(
            &self.runtime,
            self.job.to_str().unwrap(),
            input,
            Some("fixture"),
        )
        .unwrap();
        orbit_core::app::run::wait_pipeline_runs(
            &self.runtime,
            std::slice::from_ref(&submitted.run_id),
            10,
            1,
            Some("fixture"),
        )
        .unwrap();
        orbit_core::app::run::show_job_run_observed(self.runtime.stored(), &submitted.run_id)
            .unwrap()
    }

    fn pin(&self) {
        task::update_task_as_human(
            &self.runtime,
            &self.task,
            TaskUpdateParams {
                crew: Some(Some("normal".into())),
                ..Default::default()
            },
            "fixture operator".into(),
        )
        .unwrap();
    }
}

fn actor() -> ExperimentActor {
    ExperimentActor {
        actor: "fixture operator".into(),
        reason: Some("admission regression".into()),
    }
}

#[test]
fn ended_treatments_do_not_authorize_fresh_admission() {
    if !crate::dispatch_admission::isolated(
        "experiment_lifecycle::admission::ended_treatments_do_not_authorize_fresh_admission",
    ) {
        return;
    }
    for end in [
        ExperimentChange::Conclude { arm: None },
        ExperimentChange::Abandon,
    ] {
        let f = Fixture::new();
        let first = f.admit(None);
        let frozen = first.input.as_ref().unwrap();
        assert_eq!(frozen["crew_selection"]["crew"], "treated");
        let rows = experiment::task_experiments(f.runtime.stored(), &f.task).unwrap();
        experiment::change_experiment(&f.runtime, &f.experiment, end, actor()).unwrap();
        let events = serde_json::to_value(
            experiment::experiment_view(f.runtime.stored(), &f.experiment).unwrap(),
        )
        .unwrap()["events"]
            .clone();
        let next = f.admit(None);
        let input = next.input.unwrap();
        assert_eq!(
            input["crew_selection"]["crew"], "normal",
            "an ended experiment cannot authorize fresh treatment"
        );
        assert_eq!(input["experiment_capture"]["assignments"][0]["live"], false);
        assert!(input["crew_selection"]["experiment_overlay_digest"].is_null());
        assert_eq!(
            experiment::task_experiments(f.runtime.stored(), &f.task).unwrap(),
            rows
        );
        assert_eq!(
            serde_json::to_value(
                experiment::experiment_view(f.runtime.stored(), &f.experiment).unwrap()
            )
            .unwrap()["events"],
            events
        );
        assert_eq!(
            orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &first.run_id)
                .unwrap()
                .input
                .as_ref(),
            Some(frozen)
        );
        // Public resume must copy the admitted contract even after conclusion.
        let mut failed = first.clone();
        failed.state = JobRunState::Failed;
        failed.finished_at = Some(chrono::Utc::now());
        f.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                tx.job_run()
                    .put(&f.runtime.base().workspace_id().unwrap(), &failed, None)
            })
            .unwrap();
        let resumed = orbit_core::app::run::submit_resume_run(
            &f.runtime,
            &first.run_id,
            Some("fixture"),
            None,
        )
        .unwrap();
        orbit_core::app::run::wait_pipeline_runs(
            &f.runtime,
            std::slice::from_ref(&resumed.run_id),
            10,
            1,
            Some("fixture"),
        )
        .unwrap();
        let resumed =
            orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &resumed.run_id)
                .unwrap()
                .input
                .unwrap();
        assert_eq!(resumed["experiment_capture"], frozen["experiment_capture"]);
        assert_eq!(resumed["crew_selection"], frozen["crew_selection"]);
        f.pin();
        assert_eq!(
            f.admit(None).input.unwrap()["crew_selection"]["crew"],
            "normal"
        );
        assert_eq!(
            f.admit(Some("normal")).input.unwrap()["crew_selection"]["source"],
            "explicit"
        );
    }
}

#[test]
fn later_operator_crew_wins_over_running_enrollment_and_force() {
    if !crate::dispatch_admission::isolated(
        "experiment_lifecycle::admission::later_operator_crew_wins_over_running_enrollment_and_force",
    ) {
        return;
    }
    let f = Fixture::new();
    f.admit(None);
    let rows = experiment::task_experiments(f.runtime.stored(), &f.task).unwrap();
    f.pin();
    let fresh = f.admit(None).input.unwrap();
    assert_eq!(fresh["crew_selection"]["crew"], "normal");
    assert_eq!(fresh["crew_selection"]["source"], "task.crew");
    assert_eq!(fresh["experiment_capture"]["assignments"][0]["live"], false);
    assert_eq!(
        experiment::task_experiments(f.runtime.stored(), &f.task).unwrap(),
        rows
    );
    assert!(fresh["crew_selection"]["experiment_suppressions"].is_array());
    let f = Fixture::new();
    f.pin();
    experiment::force_experiment_assignment(f.runtime.host(), &f.experiment, &f.task, "treatment")
        .unwrap();
    assert_eq!(
        f.admit(None).input.unwrap()["crew_selection"]["crew"],
        "treated"
    );
    let explicit = f.admit(Some("normal")).input.unwrap();
    assert_eq!(explicit["crew_selection"]["source"], "explicit");
    assert!(explicit["crew_selection"]["experiment_overlay_digest"].is_null());
    f.pin();
    assert_eq!(
        f.admit(None).input.unwrap()["crew_selection"]["crew"],
        "normal"
    );
    assert!(experiment::task_experiments(f.runtime.stored(), &f.task).unwrap()[0].forced);
}

#[test]
fn explicit_same_crew_does_not_count_as_experiment_treatment() {
    if !crate::dispatch_admission::isolated(
        "experiment_lifecycle::admission::explicit_same_crew_does_not_count_as_experiment_treatment",
    ) {
        return;
    }
    let f = Fixture::new();
    // Fix the enrolled arm to isolate readout behavior from hash allocation.
    f.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            orbit_core::app::experiment::assign_experiments(
                tx,
                &f.runtime.base().workspace_id().unwrap(),
                &f.task,
                orbit_core::app::experiment::AssignmentMode::AdmitEnabled,
                &|records, _, _| {
                    let record = records
                        .iter()
                        .find(|record| record.experiment.id == f.experiment)
                        .unwrap();
                    let arm = record
                        .arms
                        .iter()
                        .find(|arm| arm.name == "treatment")
                        .unwrap();
                    Ok(vec![orbit_store::contract::ExperimentAssignment {
                        experiment: f.experiment.clone(),
                        task_id: f.task.clone(),
                        arm: Some(arm.name.clone()),
                        segment: Some(record.experiment.segment),
                        digest: Some(arm.overlay_digest.clone()),
                        assigned_at: chrono::Utc::now(),
                        forced: false,
                        exclusion_reason: None,
                    }])
                },
            )
        })
        .unwrap();
    f.admit(None);
    let before = experiment::experiment_readout(f.runtime.stored(), &f.experiment, None).unwrap();
    let treatment = before
        .arms
        .iter()
        .find(|arm| arm.name == "treatment")
        .unwrap();
    assert_eq!(treatment.delivery.as_ref().unwrap().delivered, 1);
    let explicit = f.admit(Some("treated")).input.unwrap();
    assert_eq!(explicit["crew_selection"]["source"], "explicit");
    assert!(explicit["crew_selection"]["experiment_overlay_digest"].is_null());
    let after = experiment::experiment_readout(f.runtime.stored(), &f.experiment, None).unwrap();
    let treatment = after
        .arms
        .iter()
        .find(|arm| arm.name == "treatment")
        .unwrap();
    assert_eq!(treatment.n, 1);
    assert_eq!(
        treatment.delivery.as_ref().unwrap().delivered,
        0,
        "an explicit choice is not delivered experimental treatment even when crew names coincide"
    );
    assert_eq!(
        treatment.assignment_digests,
        before
            .arms
            .iter()
            .find(|arm| arm.name == "treatment")
            .unwrap()
            .assignment_digests
    );
}

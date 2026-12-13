//! A job declaring `checkout: none` needs an owner-issued, tool-scoped run
//! binding, which only a detached submission carries. The foreground entry and
//! its replay route refuse it before any run row exists, so the provider never
//! starts in the normal repository checkout.

use chrono::Utc;
use orbit_core::runtime::{JobRuns, OrbitRuntime};
use orbit_types::workflow::JobRunState;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::TempDir;

const JOB: &str = "checkout_none_fixture";

struct Fixture {
    _root: TempDir,
    runtime: OrbitRuntime,
    jobs: Arc<JobRuns>,
    job: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("global");
        let workspace = root.path().join("repo/.orbit");
        let jobs_dir = global.join("resources/jobs");
        std::fs::create_dir_all(&jobs_dir).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let job = jobs_dir.join(format!("{JOB}.yaml"));
        std::fs::write(
            &job,
            serde_json::to_string(&json!({
                "schemaVersion": 2, "kind": "Job",
                "metadata": {"name": JOB},
                "spec": {"state": "enabled", "checkout": "none", "steps": []}
            }))
            .unwrap(),
        )
        .unwrap();
        let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
        let jobs = JobRuns::shared(
            runtime.sqlite_store().unwrap(),
            runtime.workspace_id().unwrap(),
        );
        Self {
            _root: root,
            runtime,
            jobs,
            job,
        }
    }

    fn run_count(&self) -> usize {
        orbit_core::app::run::list_job_runs(self.runtime.run(), Default::default())
            .unwrap()
            .len()
    }
}

fn assert_refused(error: &orbit_common::OrbitError) {
    let message = error.to_string();
    assert!(message.contains("checkout: none"), "{message}");
    assert!(message.contains("tool-scoped run binding"), "{message}");
}

#[test]
fn foreground_run_of_a_checkout_none_job_is_refused_before_any_run_row() {
    let fixture = Fixture::new();
    let error =
        orbit_core::app::run::run_job_v2_from_yaml(fixture.runtime.run(), &fixture.job, json!({}))
            .unwrap_err();
    assert_refused(&error);
    assert_eq!(fixture.run_count(), 0, "a refused run inserts no run row");
}

#[test]
fn foreground_replay_of_a_checkout_none_job_is_refused_before_any_run_row() {
    let fixture = Fixture::new();
    // A detached submission ran the job earlier; its replay takes the
    // foreground route, which holds no binding.
    let source = fixture
        .jobs
        .insert_job_run(JOB, 1, Utc::now(), Some(json!({})), None)
        .unwrap();
    fixture
        .jobs
        .mark_job_run_running(&source.run_id, Utc::now(), std::process::id())
        .unwrap();
    fixture
        .jobs
        .finalize_job_run(&source.run_id, JobRunState::Success, Utc::now(), Some(0))
        .unwrap();
    let before = fixture.run_count();

    let error =
        orbit_core::app::run::replay_job_run(fixture.runtime.run(), &source.run_id).unwrap_err();
    assert_refused(&error);
    assert_eq!(
        fixture.run_count(),
        before,
        "a refused replay inserts no run row"
    );
}

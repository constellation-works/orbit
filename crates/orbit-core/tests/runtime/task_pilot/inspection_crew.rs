//! A pilot run that finds no crew able to inspect source fails with the typed
//! `inspection_crew_unavailable` step code, persisted through the real job run
//! and its finalizer rather than seeded by hand.

use orbit_types::workflow::JobRunState;
use serde_json::json;

use super::Workspace;

fn a_pilot_without_an_inspection_capable_crew_records_the_typed_step_code() {
    // `gemini` declares no `inspection_args`, so the only crew cannot inspect.
    let workspace = Workspace::with_config(
        "[workflow]\ndefault_crew = \"gemini_only\"\n\
         [crews.gemini_only]\nprovider = \"gemini\"\nmodel = \"fixture-gemini\"\n",
    );
    let task = workspace.task("pilot finds no crew that can inspect");
    let job = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets/jobs/task_pilot_pipeline.yaml");
    let outcome = orbit_core::app::run::run_job_v2_from_yaml(
        workspace.runtime.run(),
        &job,
        json!({"task_ids": [task.id], "workspace_path": workspace.repo, "base_branch": "main"}),
    )
    .unwrap();
    assert!(!outcome.success, "no crew can inspect: {outcome:?}");
    let stored =
        orbit_core::app::run::show_job_run(workspace.runtime.run(), &outcome.run_id).unwrap();
    assert_eq!(stored.state, JobRunState::Failed, "{:?}", stored.steps);
    let step = stored.steps.last().expect("a failure step");
    assert_eq!(
        step.error_code.as_deref(),
        Some("inspection_crew_unavailable"),
        "{step:?}"
    );
    let message = step.error_message.as_deref().unwrap();
    assert!(message.contains("inspection_crew_unavailable"), "{message}");
}

crate::scenario_table!(
    a_pilot_without_an_inspection_capable_crew_scenarios,
    a_pilot_without_an_inspection_capable_crew_records_the_typed_step_code,
);

//! Which crew `prepare_escalation_triage` draws each triager from. A pilot
//! warning reads `workflow.purpose_crews.pilot_warning_triage` while it is set
//! and holds a crew whose executor declares `inspection_args`, else
//! `workflow.hard_complexity_crews`, and passes over the crew that wrote the
//! held assessment while the pool offers another. Crew names are fixture policy; providers matter only in that
//! `gemini` declares no `inspection_args`.

use chrono::Utc;
use orbit_core::app::task;
use orbit_core::runtime::context::ActorIdentity;
use orbit_engine::Dispatch;
use orbit_types::workflow::{ActivityCrewDraw, JobRunState, PipelineState};
use serde_json::{Value, json};

use super::recovery_fixture::{Fixture, fixture_with_config};

const TASK_PILOT_POOL: &str = "workflow.purpose_crews.task_pilot";

const CREWS: &str = r#"
[crews.hard_lane]
provider = "codex"
model = "fixture-hard"

[crews.pilot_codex]
provider = "codex"
model = "fixture-pilot-codex"

[crews.pilot_claude]
provider = "claude"
model = "fixture-pilot-claude"

[crews.pilot_gemini]
provider = "gemini"
model = "fixture-pilot-gemini"

"#;

/// A fixture whose hard tier names `hard_lane`, with `purposes` as the
/// `[workflow.purpose_crews]` body.
fn triage_fixture(purposes: &str) -> Fixture {
    let purpose_table = if purposes.is_empty() {
        String::new()
    } else {
        format!("[workflow.purpose_crews]\n{purposes}\n")
    };
    fixture_with_config(&format!(
        "[workflow]\ndefault_crew = \"hard_lane\"\nhard_complexity_crews = [\"hard_lane\"]\n\
         {purpose_table}{CREWS}"
    ))
}

/// `prepare_escalation_triage` for `subject` over `task`.
fn prepare(fx: &Fixture, subject: &str, task: &str) -> Value {
    let prepared = orbit_core::test_support::EngineHost::new(fx.runtime.run())
        .run_deterministic(
            "prepare_escalation_triage",
            &json!({}),
            &json!({
                "subject": subject, "task_ids": [task],
                "workspace_path": fx.repo, "base_branch": "main",
            }),
            orbit_tools::ToolContext::default(),
        )
        .unwrap();
    assert_eq!(prepared["task_ids"], json!([task]), "{prepared}");
    prepared
}

/// The prepared row, its partition's crew, and the partition's recorded draw
/// for `task`: `(crew, source, eligible members)`. The three agree.
fn drawn(prepared: &Value, task: &str) -> (String, String, Vec<String>) {
    let row = &prepared["tasks"][0];
    assert_eq!(row["task_id"], task, "{prepared}");
    let crew = row["crew"].as_str().unwrap().to_string();
    let partition = &prepared["partitions"][0];
    assert_eq!(partition["crew"], json!(crew), "{prepared}");
    let draw = &partition["draws"][0];
    assert_eq!(draw["task_id"], task, "{prepared}");
    assert_eq!(draw["source"], row["crew_source"], "{prepared}");
    assert_eq!(draw["eligible_pool"], row["eligible_pool"], "{prepared}");
    let members = row["eligible_pool"]
        .as_array()
        .unwrap()
        .iter()
        .map(|member| member["name"].as_str().unwrap().to_string())
        .collect();
    (
        crew,
        row["crew_source"].as_str().unwrap().to_string(),
        members,
    )
}

/// A `proposed` task whose latest task-pilot assessment holds promotion on a
/// warning, written by the pilot run `author` drew for (`None`: no run).
pub(super) fn held_pilot_warning(fx: &Fixture, author: Option<&str>) -> String {
    let created = orbit_core::adapter::tool_execution::run_tool(
        fx.runtime.run(),
        "orbit.task.add",
        json!({
            "title": "A task its pilot held on a warning",
            "description": "Escalation triage crew fixture task.",
            "acceptance_criteria": ["Triaged."],
            "complexity": "low",
            "type": "chore",
            "workspace": fx.repo.to_string_lossy(),
            "model": "codex",
        }),
    )
    .unwrap();
    let task = created["id"].as_str().unwrap().to_string();
    // The task pilot seals the feasibility rules it ran under; a receipt
    // without the current digest is stale and cannot be approved.
    let mut audit = json!({
        "assessment": {
            "surface_warnings": [
                {"text": "The change reaches an unnamed surface.", "holds_promotion": true}
            ],
        },
        "pilot_feasibility_rules": orbit_core::test_support::pilot_feasibility_rules_digest(),
    });
    if let Some(author) = author {
        let jobs = orbit_core::runtime::JobRuns::shared(
            fx.runtime.sqlite_store().unwrap(),
            fx.runtime.workspace_id().unwrap(),
        );
        let run = jobs
            .insert_job_run("task_pilot_pipeline", 1, Utc::now(), None, None)
            .unwrap();
        let mut state =
            PipelineState::new(run.run_id.clone(), "task_pilot_pipeline".into(), json!({}));
        state.activity_crew_draws.insert(
            TASK_PILOT_POOL.to_string(),
            ActivityCrewDraw {
                crew: author.to_string(),
                source: TASK_PILOT_POOL.into(),
                eligible_pool: Vec::new(),
                auto_effort: None,
            },
        );
        orbit_core::app::run::write_run_state(fx.runtime.stored(), &run.run_id, &state).unwrap();
        audit["pilot_run_id"] = json!(run.run_id);
    }
    // A comment is a pilot receipt only when the task pilot wrote it.
    orbit_core::adapter::tool_execution::run_tool(
        (orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap(),
            ActorIdentity::human("task-pilot"),
        ))
        .run(),
        "orbit.task.update",
        json!({
            "id": task,
            "comment": format!("operation_id={}\n{audit}", "b".repeat(64)),
            "workspace": fx.repo.to_string_lossy(),
        }),
    )
    .unwrap();
    task
}

fn a_pilot_warning_draws_from_its_purpose_pool_and_records_it_as_the_source() {
    let fx = triage_fixture("pilot_warning_triage = [\"pilot_codex:1\", \"pilot_gemini:500\"]");
    let task = held_pilot_warning(&fx, None);
    let (crew, source, members) = drawn(&prepare(&fx, "pilot_warning", &task), &task);
    // `pilot_gemini` holds nearly every ticket but cannot inspect source, so
    // it is never drawn.
    assert_eq!(crew, "pilot_codex");
    assert_eq!(source, "purpose:pilot_warning_triage");
    assert_eq!(members, ["pilot_codex"]);
}

fn an_unset_pilot_warning_pool_draws_from_the_hard_tier_as_before() {
    let fx = triage_fixture("");
    let task = held_pilot_warning(&fx, None);
    let prepared = prepare(&fx, "pilot_warning", &task);
    let (crew, source, members) = drawn(&prepared, &task);
    assert_eq!((crew.as_str(), source.as_str()), ("hard_lane", "pool:hard"));
    assert_eq!(members, ["hard_lane"]);
    assert_eq!(prepared["tasks"][0]["tier"], "hard", "{prepared}");
}

fn a_pool_without_an_inspection_capable_member_falls_back_to_the_hard_tier() {
    let fx = triage_fixture("pilot_warning_triage = [\"pilot_gemini\"]");
    let task = held_pilot_warning(&fx, None);
    let (crew, source, _) = drawn(&prepare(&fx, "pilot_warning", &task), &task);
    assert_eq!((crew.as_str(), source.as_str()), ("hard_lane", "pool:hard"));
}

fn the_retired_block_subject_is_refused_and_points_at_final_recovery() {
    let fx = triage_fixture("");
    let task = fx.task(&[]);
    fx.escalate(&task);
    let error = orbit_core::test_support::EngineHost::new(fx.runtime.run())
        .run_deterministic(
            "prepare_escalation_triage",
            &json!({}),
            &json!({
                "subject": "block", "task_ids": [task],
                "workspace_path": fx.repo, "base_branch": "main",
            }),
            orbit_tools::ToolContext::default(),
        )
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("retired") && error.contains("final recovery"),
        "{error}"
    );
    assert_eq!(fx.status(&task), "blocked", "nothing changed");
}

fn partitions_stay_crew_homogeneous_with_at_most_five_tasks_each() {
    let fx = triage_fixture("pilot_warning_triage = [\"pilot_codex\", \"pilot_claude\"]");
    // A draw passes over the assessment's author while the pool has another
    // crew, so the authors pin each task's triager: six land on `pilot_codex`
    // (more than one partition's cap) and two on `pilot_claude`.
    let authors = [
        "pilot_claude",
        "pilot_claude",
        "pilot_claude",
        "pilot_claude",
        "pilot_claude",
        "pilot_claude",
        "pilot_codex",
        "pilot_codex",
    ];
    let tasks = authors
        .iter()
        .map(|author| held_pilot_warning(&fx, Some(author)))
        .collect::<Vec<_>>();
    let prepared = orbit_core::test_support::EngineHost::new(fx.runtime.run())
        .run_deterministic(
            "prepare_escalation_triage",
            &json!({}),
            &json!({"subject": "pilot_warning", "workspace_path": fx.repo, "base_branch": "main"}),
            orbit_tools::ToolContext::default(),
        )
        .unwrap();
    assert_eq!(prepared["task_count"], tasks.len(), "{prepared}");
    let task_crew = |id: &Value| {
        prepared["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["task_id"] == *id)
            .map(|row| row["crew"].clone())
            .unwrap_or_else(|| panic!("no prepared row for {id}: {prepared}"))
    };
    let mut crews = std::collections::BTreeSet::new();
    let sizes = prepared["partitions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|partition| {
            let ids = partition["task_ids"].as_array().unwrap();
            for id in ids {
                assert_eq!(
                    task_crew(id),
                    partition["crew"],
                    "partition mixes crews: {prepared}"
                );
            }
            crews.insert(partition["crew"].as_str().unwrap().to_string());
            assert!(
                partition["draws"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|draw| draw["source"] == "purpose:pilot_warning_triage"),
                "{prepared}"
            );
            ids.len()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        crews.into_iter().collect::<Vec<_>>(),
        ["pilot_claude", "pilot_codex"],
        "the pool must yield both crews: {prepared}"
    );
    assert_eq!(sizes.iter().sum::<usize>(), tasks.len());
    assert!(sizes.iter().all(|size| *size <= 5), "{sizes:?}");
    assert!(
        sizes.len() >= 3,
        "six same-crew tasks must split across partitions: {sizes:?}"
    );
}

fn a_capped_automatic_pass_reports_its_tail_as_unexamined() {
    let fx = triage_fixture("");
    let selected = held_pilot_warning(&fx, None);
    let qualifying_tail = held_pilot_warning(&fx, None);
    let not_held = orbit_core::adapter::tool_execution::run_tool(
        fx.runtime.run(),
        "orbit.task.add",
        json!({
            "title": "A proposed task without a pilot hold",
            "description": "This task is not a triage candidate.",
            "acceptance_criteria": ["Not counted as qualifying work."],
            "complexity": "low",
            "type": "chore",
            "workspace": fx.repo.to_string_lossy(),
        }),
    )
    .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();
    let already_triaging = held_pilot_warning(&fx, None);
    let jobs = orbit_core::runtime::JobRuns::shared(
        fx.runtime.sqlite_store().unwrap(),
        fx.runtime.workspace_id().unwrap(),
    );
    let run = jobs
        .insert_job_run("escalation_triage_pipeline", 1, Utc::now(), None, None)
        .unwrap();
    let mut state = PipelineState::new(
        run.run_id.clone(),
        "escalation_triage_pipeline".into(),
        json!({}),
    );
    state.step_states.insert(0, JobRunState::Success);
    state.step_outputs.insert(
        0,
        json!({
            "mode": "automatic", "workspace_path": fx.repo,
            "task_ids": [already_triaging], "tasks": [], "partitions": [],
        }),
    );
    orbit_core::app::run::write_run_state(fx.runtime.stored(), &run.run_id, &state).unwrap();

    let prepare_automatic = |max_tasks| {
        orbit_core::test_support::EngineHost::new(fx.runtime.run())
            .run_deterministic(
                "prepare_escalation_triage",
                &json!({}),
                &json!({
                    "subject": "pilot_warning", "max_tasks": max_tasks,
                    "workspace_path": fx.repo, "base_branch": "main",
                }),
                orbit_tools::ToolContext::default(),
            )
            .unwrap()
    };
    // Without the cap, the tail has one qualifier, one silent non-candidate
    // and one task rejected because another live run already holds it.
    let uncapped = prepare_automatic(4);
    assert_eq!(uncapped["task_ids"], json!([selected, qualifying_tail]));
    assert_eq!(
        uncapped["excluded_by_reason"],
        json!({"already_triaging": 1})
    );
    assert_eq!(fx.status(&not_held), "proposed");

    let capped = prepare_automatic(1);
    assert_eq!(capped["task_ids"], json!([selected]));
    assert_eq!(
        capped["excluded_by_reason"],
        json!({"unexamined_after_max_tasks": 3}),
        "the unexamined tail must not claim that rejected tasks qualify: {capped}"
    );
}

fn a_pilot_warning_passes_over_the_assessments_author_while_the_pool_has_another() {
    // The author holds almost every ticket, so a draw that did not pass it
    // over would all but always pick it.
    let fx = triage_fixture("pilot_warning_triage = [\"pilot_codex:1\", \"pilot_claude:1000\"]");
    let task = held_pilot_warning(&fx, Some("pilot_claude"));
    let prepared = prepare(&fx, "pilot_warning", &task);
    let (crew, source, members) = drawn(&prepared, &task);
    assert_eq!(crew, "pilot_codex");
    assert_eq!(source, "purpose:pilot_warning_triage");
    assert_eq!(members, ["pilot_codex"]);
    assert_eq!(
        prepared["tasks"][0]["assessment_crew"], "pilot_claude",
        "{prepared}"
    );
}

fn unreadable_pilot_comments_are_not_reported_as_not_held() {
    use orbit_core::app::run::{EscalationTriageRefusal, EscalationTriageSubmitError};
    use orbit_types::workflow::JobRunTrigger;

    let fx = triage_fixture("");
    let task = proposed_task(&fx, "A task whose pilot comment cannot be read");
    let audit = json!({
        "assessment_artifact": "pilot/missing-assessment.json",
        "assessment_sha256": "deadbeef",
    });
    orbit_core::adapter::tool_execution::run_tool(
        (orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&fx.global, &fx.repo.join(".orbit")).unwrap(),
            ActorIdentity::human("task-pilot"),
        ))
        .run(),
        "orbit.task.update",
        json!({
            "id": task,
            "comment": format!("operation_id={}\n{audit}", "c".repeat(64)),
            "workspace": fx.repo.to_string_lossy(),
        }),
    )
    .unwrap();

    let row = task::get_task_row(fx.runtime.stored(), &task).unwrap();
    let eligibility =
        orbit_core::app::run::escalation_triage_eligibility_json(fx.runtime.run(), &row)
            .unwrap()
            .expect("the detail readout stays up");
    assert_eq!(eligibility["available"], json!(false));
    assert_eq!(eligibility["subject"], json!("pilot_warning"));
    assert_eq!(eligibility["reason"], json!("comments_unreadable"));
    let submitted = orbit_core::app::run::submit_explicit_escalation_triage(
        fx.runtime.run(),
        &task,
        Some("operator"),
        JobRunTrigger::cli(),
    );
    assert!(
        matches!(submitted, Err(EscalationTriageSubmitError::Runtime(_))),
        "an unreadable comment is a store failure, not a missing hold: {submitted:?}"
    );

    let plain = proposed_task(&fx, "A proposed task with no pilot warning");
    let plain_row = task::get_task_row(fx.runtime.stored(), &plain).unwrap();
    assert!(
        orbit_core::app::run::escalation_triage_eligibility_json(fx.runtime.run(), &plain_row)
            .unwrap()
            .is_none()
    );
    let not_held = orbit_core::app::run::submit_explicit_escalation_triage(
        fx.runtime.run(),
        &plain,
        Some("operator"),
        JobRunTrigger::cli(),
    );
    match not_held {
        Err(EscalationTriageSubmitError::Refused(EscalationTriageRefusal::NotEligible {
            reason,
            ..
        })) => assert_eq!(reason, "not_held"),
        other => panic!("a readable task with no warning stays not held: {other:?}"),
    }
}

fn proposed_task(fx: &Fixture, title: &str) -> String {
    orbit_core::adapter::tool_execution::run_tool(
        fx.runtime.run(),
        "orbit.task.add",
        json!({
            "title": title,
            "description": "Escalation triage comment-read fixture.",
            "acceptance_criteria": ["Diagnosed."],
            "complexity": "low",
            "type": "chore",
            "workspace": fx.repo.to_string_lossy(),
            "model": "codex",
        }),
    )
    .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

fn a_pilot_warning_draws_its_author_when_the_pool_offers_no_other_member() {
    let fx = triage_fixture("pilot_warning_triage = [\"pilot_claude\", \"pilot_gemini\"]");
    let task = held_pilot_warning(&fx, Some("pilot_claude"));
    let (crew, source, _) = drawn(&prepare(&fx, "pilot_warning", &task), &task);
    assert_eq!(crew, "pilot_claude");
    assert_eq!(source, "purpose:pilot_warning_triage");
}

/// With no crew that can inspect source, the real job run fails at prepare,
/// and the persisted failed step carries the typed `inspection_crew_unavailable`
/// code beside its human-readable reason.
fn a_triage_without_an_inspection_capable_crew_records_the_typed_step_code() {
    let fx = fixture_with_config(
        "[workflow]\ndefault_crew = \"pilot_gemini\"\nhard_complexity_crews = [\"pilot_gemini\"]\n\
         [crews.pilot_gemini]\nprovider = \"gemini\"\nmodel = \"fixture-pilot-gemini\"\n",
    );
    let task = held_pilot_warning(&fx, None);
    for (dir, name) in [
        ("activities", "prepare_escalation_triage"),
        ("activities", "triage_escalation"),
    ] {
        let target = fx.global.join("resources").join(dir);
        orbit_common::fs::io::create_private_dir_all(&target).unwrap();
        let file = format!("{name}.yaml");
        std::fs::copy(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("assets")
                .join(dir)
                .join(&file),
            target.join(&file),
        )
        .unwrap();
    }
    let job = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("assets/jobs/escalation_triage_pipeline.yaml");
    let outcome = orbit_core::app::run::run_job_v2_from_yaml(
        fx.runtime.run(),
        &job,
        json!({
            "subject": "pilot_warning", "task_ids": [task],
            "workspace_path": fx.repo, "base_branch": "main",
        }),
    )
    .unwrap();
    assert!(!outcome.success, "no crew can triage: {outcome:?}");
    let stored = orbit_core::app::run::show_job_run(fx.runtime.run(), &outcome.run_id).unwrap();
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
    mutable_scenarios,
    a_pilot_warning_draws_from_its_purpose_pool_and_records_it_as_the_source,
    an_unset_pilot_warning_pool_draws_from_the_hard_tier_as_before,
    a_pool_without_an_inspection_capable_member_falls_back_to_the_hard_tier,
    the_retired_block_subject_is_refused_and_points_at_final_recovery,
    partitions_stay_crew_homogeneous_with_at_most_five_tasks_each,
    a_capped_automatic_pass_reports_its_tail_as_unexamined,
    a_pilot_warning_passes_over_the_assessments_author_while_the_pool_has_another,
    a_pilot_warning_draws_its_author_when_the_pool_offers_no_other_member,
    a_triage_without_an_inspection_capable_crew_records_the_typed_step_code,
);

crate::scenario_table!(
    unreadable_pilot_comments_are_not_reported_as_not_held_scenarios,
    unreadable_pilot_comments_are_not_reported_as_not_held,
);

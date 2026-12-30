//! Drain approval decides at its own lock: an operator write that wins the
//! race between the pilot write and the approval transition is honoured.

use chrono::Utc;
use orbit_engine::Dispatch;
use orbit_tools::ToolContext;
use orbit_types::task::{
    NO_AUTO_APPROVE_TAG, Task, TaskComplexity, TaskHistoryEntry, TaskRelation, TaskRelationType,
    TaskStatus,
};
use orbit_types::workflow::{ChildDispatch, JobRunState, PipelineState};
use serde_json::{Value, json};

use super::persist::{Workspace, proof, workspace};
use crate::adapter::command::ToolEntryPoint;
use crate::adapter::command::execute_tool_command_dispatch_with_session_context;
use crate::adapter::tool_host::ToolHostRun;
use crate::adapter::tool_host::build_orbit_tool_host;
use crate::app;
use crate::app::resident::begin_resident_cycle;
use crate::app::run::read_run_state;
use crate::app::run::write_run_state;
use crate::app::task;
use crate::app::task::EngineHostPort;
use crate::app::task::TaskRecordUpdateParams;
use crate::app::task::pilot;
use crate::app::task::pilot::PilotAdmissionHold;
use crate::app::task::pilot::drain_promotion::approval_hook::{self, Hook};
use crate::app::task::pilot::drain_promotion::held_classification;
use crate::app::task::pilot::get_task_pilot_comments;
use crate::app::task::pilot::promotion::task_pilot_warnings;
use crate::app::task::pilot::record_pilot_admission_as_human;
use crate::app::task::{TaskAddParams, TaskUpdateParams};
use crate::runtime::Run;

/// A running run of `job`, as the drain and its pilot child are.
fn running(runtime: &Run, job: &str, input: Value) -> String {
    let jobs = runtime.stored().stores().jobs();
    let run = jobs
        .insert_job_run(job, 1, Utc::now(), Some(input), None)
        .expect("insert run");
    write_run_state(
        runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id, json!({})),
    )
    .expect("write run state");
    jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
        .expect("mark run running");
    run.run_id
}

/// An `--approve-proposed` drain and the detached pilot child it dispatched.
fn drain_with_pilot(runtime: &Run, task_id: &str) -> (String, String) {
    let drain = running(
        runtime,
        "workspace_auto_pipeline",
        json!({"approve_proposed": true}),
    );
    let pilot = running(
        runtime,
        "task_pilot_pipeline",
        json!({"task_ids": [task_id]}),
    );
    let mut state = read_run_state(runtime.stored(), &drain)
        .expect("read drain state")
        .expect("drain state");
    state.record_child_dispatch(ChildDispatch::submitted(
        pilot.clone(),
        "task_pilot_pipeline".into(),
        "invoke_detached".into(),
        false,
        false,
        Utc::now(),
    ));
    write_run_state(runtime.stored(), &drain, &state).expect("record pilot dispatch");
    (drain, pilot)
}

fn qualifying_task(runtime: &Run) -> Task {
    task::add_task(
        runtime,
        TaskAddParams {
            title: "scoped".to_string(),
            description: "Ship the README change.".to_string(),
            acceptance_criteria: vec!["The change is in place.".to_string()],
            plan: "Edit README.md.".to_string(),
            context_files: vec!["file:README.md".to_string()],
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .expect("add task")
}

fn action(runtime: &Run, action: &str, input: Value) -> Value {
    runtime
        .engine_host()
        .run_deterministic(action, &json!({}), &input, ToolContext::default())
        .unwrap_or_else(|error| panic!("{action}: {error}"))
}

/// Prepare and apply a clean assessment under the drain's authority, with
/// `race` run just before the approval takes its locks.
fn pilot_with_race(
    workspace: &Workspace,
    task: &Task,
    drain: &str,
    pilot: &str,
    race: Option<Hook>,
) -> Value {
    pilot_with_rationale(
        workspace,
        task,
        drain,
        pilot,
        race,
        "README.md holds the change.",
    )
}

fn pilot_with_rationale(
    workspace: &Workspace,
    task: &Task,
    drain: &str,
    pilot: &str,
    race: Option<Hook>,
    assessment_rationale: &str,
) -> Value {
    pilot_with_findings(
        workspace,
        task,
        drain,
        pilot,
        race,
        json!({
            "assessment_rationale": assessment_rationale,
        }),
    )
}

fn pilot_with_findings(
    workspace: &Workspace,
    task: &Task,
    drain: &str,
    pilot: &str,
    race: Option<Hook>,
    findings: Value,
) -> Value {
    pilot_with_findings_authority(workspace, task, pilot, race, Some(drain), findings)
}

/// Apply a current assessment without asking the drain to promote it.
fn pilot_without_promotion(workspace: &Workspace, task: &Task, findings: Value) -> Value {
    let runtime = &workspace.runtime;
    let pilot = running(
        runtime,
        "task_pilot_pipeline",
        json!({"task_ids": [task.id]}),
    );
    let applied = pilot_with_findings_authority(workspace, task, &pilot, None, None, findings);
    runtime
        .stored()
        .stores()
        .jobs()
        .finalize_job_run(&pilot, JobRunState::Success, Utc::now(), None)
        .expect("finish pilot");
    applied
}

fn task_with_unliftable_tool_requirement(runtime: &Run) -> Task {
    let params: orbit_store::contract::TaskCreateParams = serde_json::from_value(json!({
        "actor": "test",
        "title": "Stored disallowed requirement",
        "description": "Filed before the requirement was refused.",
        "acceptance_criteria": ["The stored requirement is reported before dispatch."],
        "dependencies": [],
        "relations": [],
        "tags": [],
        "required_tools": ["orbit.auto_task:update"],
        "plan": "Report the requirement.",
        "execution_summary": "",
        "context_files": ["file:README.md"],
        "created_by": "test",
        "status": TaskStatus::Proposed,
        "priority": "medium",
        "task_type": "chore",
        "external_refs": [],
        "comments": [],
    }))
    .expect("task create fixture");
    use crate::app::task::TaskRecords;
    runtime
        .stored()
        .stores()
        .task_records()
        .create(params)
        .expect("store a requirement filing would now refuse")
}

fn seed_implementation_activity(workspace: &Workspace) {
    let activities = workspace
        .runtime
        .base()
        .global_root()
        .join("resources/activities");
    std::fs::create_dir_all(&activities).expect("activity dir");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("assets/activities/agent_implement.yaml"),
        activities.join("agent_implement.yaml"),
    )
    .expect("seed agent_implement");
}

fn resident_promotion_tool_host(
    workspace: &Workspace,
) -> std::sync::Arc<dyn orbit_tools::OrbitToolHost> {
    use orbit_types::task::TaskArtifact;
    use orbit_types::tool::{McpCapability, ToolSessionContext};

    let runtime = &workspace.runtime;
    let mandate = task::add_task(
        runtime,
        TaskAddParams {
            title: "resident promotion test mandate".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .expect("assignment")
    .id
    .to_string();
    let workspace_id = runtime.base().workspace_id().expect("workspace id");
    let mandate_body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Promote held proposals after a current pilot.",
        "exit_criteria": ["A verified proposal is promoted."],
        "workspaces": [workspace_id],
        "watch": {"tasks": [], "tags": []},
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        runtime,
        &mandate,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                mandate_body.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .expect("mandate");
    execute_tool_command_dispatch_with_session_context(
        runtime,
        "orbit.resident.grant",
        json!({"task_id": mandate, "add": ["promote_held"], "workspaces": [workspace_id]}),
        None,
        None,
        ToolEntryPoint::Mcp,
        ToolSessionContext {
            effective_capabilities: [McpCapability::Operator].into(),
            ..Default::default()
        },
    )
    .expect("grant");

    let jobs = orbit_runtime::JobRuns::shared(
        runtime.stored().sqlite_store().expect("store"),
        workspace_id.clone(),
    );
    let orbit_store::contract::KeyedJobRunAdmission::Admitted(job_run) = jobs
        .insert_automation_job_run(
            "resident_cycle_pipeline",
            json!({"task_ids": [mandate]}),
            "resident-promotion-test",
        )
        .expect("cycle run")
    else {
        panic!("a fresh run key admits its run");
    };
    begin_resident_cycle(runtime, &job_run.run_id, chrono::Utc::now()).expect("begin cycle");

    let activity = orbit_tools::ActivityBinding {
        job_run_id: job_run.run_id,
        task_id: Some(mandate.clone()),
    };
    build_orbit_tool_host(
        crate::Core::within_tool_entry(runtime.clone()),
        Some(mandate),
        ToolHostRun::InProcess(Some(activity)),
        ToolSessionContext {
            workspace_id: Some(workspace_id),
            effective_capabilities: [McpCapability::Agent].into(),
            ..Default::default()
        },
    )
}

fn resident_task_update(
    tool_host: &dyn orbit_tools::OrbitToolHost,
    task_id: &str,
) -> Result<Value, orbit_common::OrbitError> {
    use orbit_common::governance::task::TaskVerb;
    use orbit_tools::OrbitBuiltinAction;

    tool_host.execute(
        OrbitBuiltinAction::Task(TaskVerb::Update),
        json!({"id": task_id, "status": "backlog"}),
        Some("codex".into()),
        None,
        None,
    )
}

fn pilot_with_findings_authority(
    workspace: &Workspace,
    task: &Task,
    pilot: &str,
    race: Option<Hook>,
    drain: Option<&str>,
    findings: Value,
) -> Value {
    let runtime = &workspace.runtime;
    let prepared = action(
        runtime,
        "prepare_task_pilot",
        json!({"task_ids": [task.id], "workspace_path": workspace.repo, "base_branch": "main"}),
    );
    let mut assessment = json!({
        "task_id": task.id,
        "context_files_before": task.context_files,
        "context_files_after": ["file:README.md"],
        "disposition": "selectors", "recommended_crew": "opus",
        "recommended_complexity": "low", "confidence": "high",
        "assessment_rationale": "README.md holds the change.",
        "validation_approach": "Inspect README.md.",
        "evidence_gaps": [], "reassessment_triggers": [], "blocked_by": [],
        "adr_conflicts": [], "utility_warnings": [], "surface_warnings": [],
        "duplicate_of": null, "already_landed": null,
    });
    for (field, value) in findings.as_object().expect("findings") {
        assessment[field] = value.clone();
    }
    let (revision, tree) = proof(&prepared);
    let mut input = json!({
        "run_id": pilot,
        "workspace_path": workspace.repo,
        "prepared": prepared,
        "results": [{
            "partition_index": 0, "observed_revision": revision, "observed_tree": tree,
            "task_ids": [task.id], "tasks": [assessment],
        }],
    });
    if let Some(drain) = drain {
        input["promotion_authorized"] = json!(true);
        input["drain_promotion"] = json!({"run_id": drain});
    }
    approval_hook::set_before_lock(race);
    let applied = runtime.engine_host().run_deterministic(
        "apply_task_pilot_results",
        &json!({}),
        &input,
        ToolContext::default(),
    );
    approval_hook::set_before_lock(None);
    let applied = applied.expect("apply task pilot results");
    assert_eq!(applied["status"], "succeeded", "{applied}");
    applied
}

fn approvals(runtime: &Run, task: &Task) -> usize {
    task::get_task_history(runtime.stored(), &task.id)
        .expect("history")
        .iter()
        .filter(|entry| entry.event == "proposal_approved")
        .count()
}

/// The race window: the operator's write lands after the pilot write and
/// after the approval's last unlocked read, before it takes the lock.
fn operator_edit(edit: TaskUpdateParams) -> Option<Hook> {
    let mut edit = Some(edit);
    Some(Box::new(
        move |runtime: &crate::runtime::Run, task_id: &str| {
            if let Some(edit) = edit.take() {
                task::update_task(runtime, task_id, edit).expect("operator edit");
            }
        },
    ))
}

#[test]
fn opt_out_landing_before_the_approval_lock_keeps_the_task_proposed() {
    let workspace = workspace(None);
    let runtime = &workspace.runtime;
    let task = qualifying_task(runtime);
    let (drain, pilot) = drain_with_pilot(runtime, &task.id);

    let applied = pilot_with_race(
        &workspace,
        &task,
        &drain,
        &pilot,
        operator_edit(TaskUpdateParams {
            tags: Some(vec![NO_AUTO_APPROVE_TAG.to_string()]),
            ..Default::default()
        }),
    );

    let decision = &applied["drain_approval"][0];
    assert_eq!(decision["decision"], "withhold", "{decision}");
    assert_eq!(
        decision["classification"], NO_AUTO_APPROVE_TAG,
        "{decision}"
    );
    assert_eq!(decision["approved"], false, "{decision}");
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .expect("task")
            .status,
        TaskStatus::Proposed
    );
    assert_eq!(approvals(runtime, &task), 0);

    // The hold binds only automation: the operator can still approve.
    task::approve_task(runtime, &task.id, None, None).expect("manual approval");
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .expect("task")
            .status,
        TaskStatus::Backlog
    );
    assert_eq!(approvals(runtime, &task), 1);
}

#[test]
fn material_edit_after_the_pilot_write_is_held_for_revalidation() {
    const TEST: &str = concat!(
        "app::task::pilot::tests::drain_promotion::",
        "material_edit_after_the_pilot_write_is_held_for_revalidation"
    );
    const MARKER: &str = "ORBIT_TEST_APPROVAL_MUTATIONS_CHILD";
    if std::env::var_os(MARKER).is_none() {
        let home = tempfile::TempDir::new().expect("child home");
        let logs = tempfile::TempDir::new().expect("child logs");
        let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
        orbit_common::test_env::clear_inherited_authority(|key| {
            command.env_remove(key);
        });
        command
            .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
            .env(MARKER, "1")
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .current_dir(home.path());
        let output = orbit_common::test_env::run_child_test(&mut command, TEST, logs.path());
        orbit_common::test_env::assert_child_test_passed(
            TEST,
            output.status,
            &output.stdout,
            &output.stderr,
        );
        return;
    }
    // Force each operator edit after a pilot-owned routing tag and crew
    // redraw, immediately before the approval lock (unit admission criterion 2).
    for (mut edit, reason, classification) in [
        (
            TaskUpdateParams {
                description: Some("Ship a different change across the CLI.".into()),
                ..Default::default()
            },
            "material_changed",
            "changed_since_pilot",
        ),
        (
            TaskUpdateParams {
                title: Some("Another title".into()),
                ..Default::default()
            },
            "material_changed",
            "changed_since_pilot",
        ),
        (
            TaskUpdateParams {
                acceptance_criteria: Some(vec!["Another criterion".into()]),
                ..Default::default()
            },
            "material_changed",
            "changed_since_pilot",
        ),
        (
            TaskUpdateParams {
                plan: Some("Another plan".into()),
                ..Default::default()
            },
            "material_changed",
            "changed_since_pilot",
        ),
        (
            TaskUpdateParams {
                context_files: Some(vec![]),
                ..Default::default()
            },
            "context_files_changed",
            "changed_since_pilot",
        ),
        (
            TaskUpdateParams {
                complexity: Some(TaskComplexity::Low),
                ..Default::default()
            },
            "complexity_changed",
            "changed_since_pilot",
        ),
        (
            TaskUpdateParams {
                tags: Some(vec!["os:linux".into(), "operator-tag".into()]),
                ..Default::default()
            },
            "tags_changed",
            "changed_since_pilot",
        ),
        (
            TaskUpdateParams {
                tags: Some(vec![]),
                ..Default::default()
            },
            "tags_changed",
            "changed_since_pilot",
        ),
        (
            TaskUpdateParams {
                crew: Some(Some("opus".into())),
                ..Default::default()
            },
            "crew_changed",
            "changed_since_pilot",
        ),
        // Pin the very crew the pilot drew: only its provenance changes.
        (
            TaskUpdateParams {
                crew: Some(Some("luna".into())),
                ..Default::default()
            },
            "crew_changed",
            "changed_since_pilot",
        ),
        (
            TaskUpdateParams {
                relations: Some(vec![]),
                ..Default::default()
            },
            "relations_changed",
            "changed_since_pilot",
        ),
        (
            TaskUpdateParams {
                tags: Some(vec!["os:linux".into(), NO_AUTO_APPROVE_TAG.into()]),
                ..Default::default()
            },
            "",
            NO_AUTO_APPROVE_TAG,
        ),
    ] {
        let workspace = workspace(Some(
            "[crews.opus]\nmodel = \"fixture\"\nprovider = \"codex\"\nbackend = \"cli\"\n\
             [crews.luna]\nmodel = \"fixture\"\nprovider = \"codex\"\nbackend = \"cli\"\n\
             [workflow]\ndefault_crew = \"opus\"\nmedium_complexity_crews = [\"luna\"]\n",
        ));
        let runtime = &workspace.runtime;
        let task = qualifying_task(runtime);
        // The finding cites a native Linux launch. A portable criterion would
        // be rejected before this race reaches approval.
        task::update_task(
            runtime,
            &task.id,
            TaskUpdateParams {
                acceptance_criteria: Some(vec![
                    "A native Linux launch shows the change is in place.".into(),
                ]),
                ..Default::default()
            },
        )
        .expect("criterion names Linux");
        if reason == "relations_changed" {
            let related = task::add_task(
                runtime,
                TaskAddParams {
                    title: "Related work".into(),
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .expect("related task");
            edit.relations = Some(vec![TaskRelation {
                relation_type: TaskRelationType::SpawnedFrom,
                target: related.id,
                regression: None,
            }]);
        }
        let (drain, pilot) = drain_with_pilot(runtime, &task.id);
        let applied = pilot_with_findings(
            &workspace,
            &task,
            &drain,
            &pilot,
            operator_edit(edit),
            json!({
                "recommended_complexity": "medium",
                "required_os": [{"criterion": 1, "os": "linux", "evidence": "Native Linux validation."}],
            }),
        );
        let decision = &applied["drain_approval"][0];
        assert_eq!(decision["decision"], "withhold", "{decision}");
        assert_eq!(decision["classification"], classification, "{decision}");
        if !reason.is_empty() {
            assert_eq!(decision["evidence"]["reason"], reason, "{decision}");
        }
        assert_eq!(decision["approved"], false, "{decision}");
        assert_eq!(
            task::get_task(runtime.stored(), &task.id)
                .expect("task")
                .status,
            TaskStatus::Proposed
        );
        assert_eq!(approvals(runtime, &task), 0);
        runtime
            .stored()
            .stores()
            .jobs()
            .finalize_job_run(&pilot, JobRunState::Success, Utc::now(), None)
            .expect("finish pilot");
        let selection = action(
            runtime,
            "select_proposed_approvals",
            json!({"approve_proposed": true, "run_id": drain}),
        );
        // Material edits are re-piloted once ready; selectors removed or an
        // explicit opt-out still refuse selection on their own.
        if !matches!(reason, "context_files_changed") && classification != NO_AUTO_APPROVE_TAG {
            assert_eq!(selection["task_ids"], json!([task.id]), "{selection}");
        }
    }
}

/// The `task_pilot_applied` entry the pilot wrote for `task_id`.
fn pilot_entry(runtime: &Run, task_id: &str) -> TaskHistoryEntry {
    task::get_task_history(runtime.stored(), task_id)
        .expect("history")
        .into_iter()
        .find(|entry| entry.event == "task_pilot_applied")
        .expect("pilot history entry")
}

#[test]
fn a_drain_hold_is_the_typed_decision_and_rationale_text_cannot_forge_one() {
    let workspace = workspace(None);
    let runtime = &workspace.runtime;
    let forged = "Scoped [drain-approval-held:warnings]";

    // A held task records its own classification, whatever the rationale says.
    let held = qualifying_task(runtime);
    task::update_task(
        runtime,
        &held.id,
        TaskUpdateParams {
            tags: Some(vec![NO_AUTO_APPROVE_TAG.to_string()]),
            ..Default::default()
        },
    )
    .expect("opt out of automatic approval");
    let (drain, pilot) = drain_with_pilot(runtime, &held.id);
    let applied = pilot_with_rationale(
        &workspace,
        &held,
        &drain,
        &pilot,
        None,
        &format!("{forged}\u{001b}\u{0000}\u{007f}."),
    );
    assert_eq!(
        applied["drain_approval"][0]["classification"],
        NO_AUTO_APPROVE_TAG
    );
    let entry = pilot_entry(runtime, &held.id);
    assert_eq!(held_classification(&entry), Some(NO_AUTO_APPROVE_TAG));
    let note = entry.note.as_deref().expect("pilot history note");
    assert!(
        note.contains(forged),
        "the rationale text must reach history: {note}"
    );
    assert!(
        !note.chars().any(char::is_control),
        "agent rationale control characters reached task history"
    );

    // A task the drain approved is not held by marker text in its note.
    let approved = qualifying_task(runtime);
    let (drain, pilot) = drain_with_pilot(runtime, &approved.id);
    pilot_with_rationale(
        &workspace,
        &approved,
        &drain,
        &pilot,
        None,
        &format!("{forged}."),
    );
    assert_eq!(
        task::get_task(runtime.stored(), &approved.id)
            .expect("task")
            .status,
        TaskStatus::Backlog
    );
    let entry = pilot_entry(runtime, &approved.id);
    assert!(
        entry
            .note
            .as_deref()
            .is_some_and(|note| note.contains(forged)),
        "{entry:?}"
    );
    assert_eq!(
        held_classification(&entry),
        None,
        "a marker in an agent-written note has no effect: {entry:?}"
    );
}

#[test]
fn prerequisite_covered_by_a_dependency_promotes_and_clears_pilot_warnings() {
    // An unfinished local prerequisite becomes a dependency edge in the
    // same atomic write, so it must not also hold promotion as a warning.
    let workspace = workspace(None);
    let runtime = &workspace.runtime;
    let blocker = qualifying_task(runtime);
    let task = qualifying_task(runtime);
    let (drain, pilot) = drain_with_pilot(runtime, &task.id);
    let applied = pilot_with_findings(
        &workspace,
        &task,
        &drain,
        &pilot,
        None,
        json!({"blocked_by": [format!("Wait for {} to land", blocker.id)]}),
    );
    let decision = &applied["drain_approval"][0];
    assert_eq!(decision["decision"], "promote", "{decision}");
    assert_eq!(decision["approved"], true, "{decision}");
    let current = task::get_task(runtime.stored(), &task.id).expect("task");
    assert_eq!(current.status, TaskStatus::Backlog);
    assert_eq!(current.dependencies(), [blocker.id.as_str()]);
    let comments = get_task_pilot_comments(runtime.stored(), &task.id).expect("comments");
    let warnings = task_pilot_warnings(
        TaskStatus::Proposed,
        &comments,
        &current.dependencies(),
        &|id: &str| {
            matches!(
                task::get_task(runtime.stored(), id),
                Ok(found) if found.status == TaskStatus::Done
            )
        },
    );
    assert!(warnings.is_empty(), "{warnings:?}");

    // A transitive unfinished prerequisite also covers the pilot warning.
    let workspace = super::persist::workspace(None);
    let runtime = &workspace.runtime;
    let upstream = qualifying_task(runtime);
    let intermediate = qualifying_task(runtime);
    task::update_task(
        runtime,
        &intermediate.id,
        TaskUpdateParams {
            dependencies: Some(vec![upstream.id.clone()]),
            ..Default::default()
        },
    )
    .expect("link intermediate");
    let task = qualifying_task(runtime);
    task::update_task(
        runtime,
        &task.id,
        TaskUpdateParams {
            dependencies: Some(vec![intermediate.id.clone()]),
            ..Default::default()
        },
    )
    .expect("link task");
    let (drain, pilot) = drain_with_pilot(runtime, &task.id);
    let applied = pilot_with_findings(
        &workspace,
        &task,
        &drain,
        &pilot,
        None,
        json!({"utility_warnings": [{
            "text": format!("Wait for {} to supply the contract", upstream.id),
            "holds_promotion": true
        }]}),
    );
    assert_eq!(
        applied["drain_approval"][0]["decision"], "promote",
        "{applied}"
    );
    assert_eq!(applied["drain_approval"][0]["approved"], true, "{applied}");
    let current = task::get_task(runtime.stored(), &task.id).expect("task");
    assert_eq!(current.status, TaskStatus::Backlog);
    assert_eq!(current.dependencies(), [intermediate.id]);

    // A prerequisite already done needs no edge and holds nothing either.
    let workspace2 = super::persist::workspace(None);
    let runtime = &workspace2.runtime;
    let done = task::add_task(
        runtime,
        TaskAddParams {
            title: "finished prerequisite".to_string(),
            description: "Already landed.".to_string(),
            acceptance_criteria: vec!["Done.".to_string()],
            plan: "Nothing.".to_string(),
            context_files: vec!["file:README.md".to_string()],
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .expect("done task");
    let task = qualifying_task(runtime);
    let (drain, pilot) = drain_with_pilot(runtime, &task.id);
    let applied = pilot_with_findings(
        &workspace2,
        &task,
        &drain,
        &pilot,
        None,
        json!({"blocked_by": [format!("Wait for {} to land", done.id)]}),
    );
    assert_eq!(
        applied["drain_approval"][0]["decision"], "promote",
        "{applied}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .expect("task")
            .status,
        TaskStatus::Backlog
    );

    // Prose naming no task, and a missing task, still hold: no edge enforces them.
    for warning in [
        "Await operator credentials".to_string(),
        "Wait for ORB-999999999 to land".to_string(),
    ] {
        let workspace3 = super::persist::workspace(None);
        let runtime = &workspace3.runtime;
        let task = qualifying_task(runtime);
        let (drain, pilot) = drain_with_pilot(runtime, &task.id);
        let applied = pilot_with_findings(
            &workspace3,
            &task,
            &drain,
            &pilot,
            None,
            json!({"blocked_by": [warning]}),
        );
        let decision = &applied["drain_approval"][0];
        assert_eq!(decision["decision"], "withhold", "{decision}");
        assert_eq!(decision["classification"], "warnings", "{decision}");
        assert_eq!(
            task::get_task(runtime.stored(), &task.id)
                .expect("task")
                .status,
            TaskStatus::Proposed
        );
    }
}

#[test]
fn prerequisite_lost_before_atomic_write_holds_both_authorities_and_replay() {
    if crate::runtime::run_isolated_test(
        "app::task::pilot::tests::drain_promotion::prerequisite_lost_before_atomic_write_holds_both_authorities_and_replay",
    ) {
        return;
    }
    use crate::app::task::pilot::persist::lock_hook::{self, Point};
    for ci_sweep in [false, true] {
        for deleted in [false, true] {
            let workspace = workspace(None);
            let runtime = &workspace.runtime;
            let blocker = qualifying_task(runtime);
            let mut task = qualifying_task(runtime);
            if ci_sweep {
                task = task::update_task(
                    runtime,
                    &task.id,
                    TaskUpdateParams {
                        tags: Some(vec![
                            "ci-failure-sweep".into(),
                            "ci-failure:fixture-key".into(),
                        ]),
                        ..Default::default()
                    },
                )
                .expect("CI filing identity");
            }
            let prepared = action(
                runtime,
                "prepare_task_pilot",
                json!({
                    "task_ids": [task.id], "workspace_path": workspace.repo, "base_branch": "main"
                }),
            );
            let warning = format!("Wait for {} to land", blocker.id);
            let (revision, tree) = proof(&prepared);
            let mut input = json!({
                "workspace_path": workspace.repo, "prepared": prepared,
                "promotion_authorized": true,
                "results": [{
                    "partition_index": 0, "observed_revision": revision, "observed_tree": tree,
                    "task_ids": [task.id], "tasks": [{
                    "task_id": task.id, "context_files_before": task.context_files,
                    "context_files_after": ["file:README.md"], "disposition": "selectors",
                    "recommended_crew": "opus", "recommended_complexity": "low",
                    "confidence": "high", "assessment_rationale": "README holds the repair.",
                    "validation_approach": "Apply through the public runtime action.",
                    "evidence_gaps": [], "reassessment_triggers": [], "blocked_by": [warning],
                    "adr_conflicts": [], "utility_warnings": [], "surface_warnings": [],
                    "duplicate_of": null, "already_landed": null
                }]}]
            });
            let field = if ci_sweep {
                input["ci_sweep_filing"] = json!({
                    "task_id": task.id, "failure_key": "fixture-key", "tested_commit": "0123abcd",
                    "workflow": "ci", "job": "test", "step": "cargo test",
                    "run_urls": ["https://github.com/example/repo/actions/runs/1"]
                });
                "ci_sweep_admission"
            } else {
                let (drain, pilot) = drain_with_pilot(runtime, &task.id);
                input["drain_promotion"] = json!({"run_id": drain});
                input["run_id"] = json!(pilot);
                "drain_approval"
            };
            let paths = runtime.base().paths().clone();
            let blocker_id = blocker.id.clone();
            let mut changed = false;
            lock_hook::set(Some(Box::new(move |point| {
                if point == Point::Discovered && !changed {
                    changed = true;
                    let writer =
                        crate::composition::from_roots(&paths.global_dir, &paths.orbit_dir)
                            .expect("writer");
                    if deleted {
                        writer
                            .stored()
                            .stores()
                            .tasks()
                            .delete_task(&blocker_id)
                            .expect("remove prerequisite before locks");
                    } else {
                        task::update_task(
                            &writer,
                            &blocker_id,
                            TaskUpdateParams {
                                status: Some(TaskStatus::Someday),
                                ..Default::default()
                            },
                        )
                        .expect("prerequisite leaves edge-eligible states before locks");
                    }
                }
            })));
            let applied = action(runtime, "apply_task_pilot_results", input.clone());
            lock_hook::set(None);
            let mut output = applied;
            for replay in [false, true] {
                if replay {
                    // Becoming edge-eligible again cannot make a replay invent
                    // the edge the first atomic write omitted.
                    if !deleted {
                        task::update_task(
                            runtime,
                            &blocker.id,
                            TaskUpdateParams {
                                status: Some(TaskStatus::Proposed),
                                ..Default::default()
                            },
                        )
                        .expect("restore prerequisite to an edge-eligible state");
                    }
                    output = action(runtime, "apply_task_pilot_results", input.clone());
                    assert_eq!(
                        output["task_outcomes"][0]["outcome"], "already_applied",
                        "{output}"
                    );
                }
                assert_eq!(output["status"], "succeeded", "{output}");
                assert_eq!(output[field][0]["decision"], "withhold", "{output}");
                assert_eq!(output[field][0]["classification"], "warnings", "{output}");
                let current = task::get_task(runtime.stored(), &task.id).expect("task");
                assert_eq!(current.status, TaskStatus::Proposed);
                assert!(current.dependencies().is_empty());
                assert_eq!(approvals(runtime, &task), 0);
                let comments =
                    get_task_pilot_comments(runtime.stored(), &task.id).expect("comments");
                let warnings = task_pilot_warnings(
                    current.status,
                    &comments,
                    &current.dependencies(),
                    &|_| false,
                );
                assert_eq!(warnings.len(), 1);
                assert_eq!(warnings[0].text, warning);
            }
            if !ci_sweep {
                assert_eq!(
                    held_classification(&pilot_entry(runtime, &task.id)),
                    Some("warnings")
                );
            }
        }
    }
}

#[test]
fn contract_conflict_holds_promotion_and_advisory_matching_criterion_does_not() {
    // A criterion naming behaviour the pinned contract contradicts is held
    // through the typed finding, which has no advisory opt-out.
    let workspace = workspace(None);
    let runtime = &workspace.runtime;
    let task = qualifying_task(runtime);
    let (drain, pilot) = drain_with_pilot(runtime, &task.id);
    let applied = pilot_with_findings(
        &workspace,
        &task,
        &drain,
        &pilot,
        None,
        json!({"contract_conflicts": [{
            "criterion": 1,
            "evidence": "README.md at the pinned revision contradicts the criterion as written",
        }]}),
    );
    let decision = &applied["drain_approval"][0];
    assert_eq!(decision["decision"], "withhold", "{decision}");
    assert_eq!(decision["classification"], "warnings", "{decision}");
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .expect("task")
            .status,
        TaskStatus::Proposed
    );
    assert_eq!(approvals(runtime, &task), 0);
    let comments = get_task_pilot_comments(runtime.stored(), &task.id).expect("comments");
    let warnings = task_pilot_warnings(TaskStatus::Proposed, &comments, &[], &|_| false);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert_eq!(warnings[0].kind, "contract_conflicts");
    assert!(warnings[0].text.contains("criterion 1"), "{warnings:?}");

    // The matching criterion is not held for this signature: an advisory
    // utility finding on an otherwise promotable task still promotes.
    let workspace2 = super::persist::workspace(None);
    let runtime = &workspace2.runtime;
    let task = qualifying_task(runtime);
    let (drain, pilot) = drain_with_pilot(runtime, &task.id);
    let applied = pilot_with_findings(
        &workspace2,
        &task,
        &drain,
        &pilot,
        None,
        json!({"utility_warnings": [{
            "text": "Criterion 1 matches the pinned contract in README.md",
            "holds_promotion": false,
        }]}),
    );
    let decision = &applied["drain_approval"][0];
    assert_eq!(decision["decision"], "promote", "{decision}");
    assert_eq!(decision["approved"], true, "{decision}");
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .expect("task")
            .status,
        TaskStatus::Backlog
    );
    assert_eq!(approvals(runtime, &task), 1);
    let approved_entry = task::get_task_history(runtime.stored(), &task.id)
        .expect("history")
        .into_iter()
        .find(|entry| entry.event == "proposal_approved")
        .expect("drain proposal_approved entry");
    assert_eq!(approved_entry.by, "program:drain");
    assert_eq!(
        approved_entry.actor.as_deref().map(|a| a.actor_kind),
        Some(orbit_types::identity::RecordActorKind::Routine)
    );
}

#[test]
fn resident_promote_held_uses_current_holding_findings_at_task_update_boundary() {
    let workspace = workspace(None);
    let runtime = &workspace.runtime;
    let tool_host = resident_promotion_tool_host(&workspace);

    let advisory = qualifying_task(runtime);
    task::update_task(
        runtime,
        &advisory.id,
        TaskUpdateParams {
            tags: Some(vec![NO_AUTO_APPROVE_TAG.to_string()]),
            ..Default::default()
        },
    )
    .expect("mark proposal as held");
    let applied = pilot_without_promotion(
        &workspace,
        &advisory,
        json!({
            "utility_warnings": [{
                "text": "An optional check may be useful.",
                "holds_promotion": false,
            }],
            "surface_warnings": [{
                "text": "A related surface could be reviewed later.",
                "holds_promotion": false,
            }],
        }),
    );
    assert_eq!(applied["status"], "succeeded", "{applied}");
    let response = resident_task_update(tool_host.as_ref(), &advisory.id)
        .expect("advisory-only assessment allows promote_held");
    assert_eq!(response["status"], "backlog", "{response}");
    assert_eq!(
        task::get_task(runtime.stored(), &advisory.id)
            .expect("task")
            .status,
        TaskStatus::Backlog
    );

    let cases = [
        (
            "holds_promotion",
            json!({
                "utility_warnings": [{
                    "text": "This warning blocks promotion.",
                    "holds_promotion": true,
                }],
            }),
        ),
        (
            "contract_conflicts",
            json!({
                "contract_conflicts": [{
                    "criterion": 1,
                    "evidence": "The pinned contract contradicts the criterion.",
                }],
            }),
        ),
        (
            "footprint_unresolved",
            json!({
                "confidence": "medium",
                "evidence_gaps": ["contracts/required.md"],
                "utility_warnings": [{
                    "text": "The required source is unreadable.",
                    "holds_promotion": true,
                    "hold": "footprint_unresolved",
                }],
            }),
        ),
    ];

    for (case, findings) in cases {
        let held = qualifying_task(runtime);
        task::update_task(
            runtime,
            &held.id,
            TaskUpdateParams {
                tags: Some(vec![NO_AUTO_APPROVE_TAG.to_string()]),
                ..Default::default()
            },
        )
        .expect("mark proposal as held");
        let applied = pilot_without_promotion(&workspace, &held, findings);
        assert_eq!(applied["status"], "succeeded", "{case}: {applied}");
        let error = resident_task_update(tool_host.as_ref(), &held.id)
            .expect_err("holding finding refuses promote_held");
        assert!(
            error
                .to_string()
                .contains("resident_held_promotion_refused"),
            "{case}: {error}"
        );
        if case == "footprint_unresolved" {
            assert!(error.to_string().contains(case), "{case}: {error}");
        }
        assert_eq!(
            task::get_task(runtime.stored(), &held.id)
                .expect("task")
                .status,
            TaskStatus::Proposed,
            "{case} must remain proposed"
        );
    }

    seed_implementation_activity(&workspace);
    let validation_held = task_with_unliftable_tool_requirement(runtime);
    task::update_task(
        runtime,
        &validation_held.id,
        TaskUpdateParams {
            tags: Some(vec![NO_AUTO_APPROVE_TAG.to_string()]),
            ..Default::default()
        },
    )
    .expect("mark validation-held proposal as held");
    let applied = pilot_without_promotion(&workspace, &validation_held, json!({}));
    assert_eq!(applied["status"], "succeeded", "{applied}");
    let comments =
        get_task_pilot_comments(runtime.stored(), &validation_held.id).expect("pilot comments");
    let warnings = task_pilot_warnings(TaskStatus::Proposed, &comments, &[], &|_| false);
    assert!(
        warnings
            .iter()
            .any(|warning| warning.kind == "validation_tool_warnings"),
        "{warnings:?}"
    );
    let error = resident_task_update(tool_host.as_ref(), &validation_held.id)
        .expect_err("validation tool finding refuses promote_held");
    assert!(
        error
            .to_string()
            .contains("resident_held_promotion_refused"),
        "validation_tool_warnings: {error}"
    );
}

#[test]
fn completed_prerequisite_lost_before_approval_still_holds() {
    if crate::runtime::run_isolated_test(
        "app::task::pilot::tests::drain_promotion::completed_prerequisite_lost_before_approval_still_holds",
    ) {
        return;
    }
    let workspace = workspace(None);
    let runtime = &workspace.runtime;
    let blocker = task::add_task(
        runtime,
        TaskAddParams {
            title: "completed prerequisite".into(),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )
    .expect("done prerequisite");
    let blocker_id = blocker.id.clone();
    let task = qualifying_task(runtime);
    let (drain, pilot) = drain_with_pilot(runtime, &task.id);
    let applied = pilot_with_findings(
        &workspace,
        &task,
        &drain,
        &pilot,
        Some(Box::new(move |runtime, _| {
            // Fixture writer runs before any approval lock; no synthetic load.
            runtime
                .stored()
                .stores()
                .tasks()
                .delete_task(&blocker_id)
                .expect("remove prerequisite");
        })),
        json!({"blocked_by": [format!("Wait for {} to land", blocker.id)]}),
    );
    assert_eq!(
        applied["drain_approval"][0]["decision"], "withhold",
        "{applied}"
    );
    assert_eq!(
        applied["drain_approval"][0]["classification"], "warnings",
        "{applied}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .expect("task")
            .status,
        TaskStatus::Proposed
    );
    assert_eq!(approvals(runtime, &task), 0);
}

fn write_stable_tier_architecture_guide(workspace: &Workspace) {
    std::fs::write(
        workspace.repo.join("ARCHITECTURE.md"),
        "# Architecture\n\n## Stability tiers\n\n- **stable**: breaking changes need owner sign-off.\n- **experimental**: free to refactor.\n- **internal**: refactor freely.\n",
    )
    .expect("write ARCHITECTURE.md");
    super::persist::git_out(&workspace.repo, &["add", "ARCHITECTURE.md"]);
    super::persist::git_out(
        &workspace.repo,
        &["commit", "-m", "add architecture stability tiers"],
    );
}

fn stable_tier_tagged_proposal(runtime: &Run, extra_tags: &[&str]) -> Task {
    let mut tags = vec!["stable-tier-breaking".to_string()];
    tags.extend(extra_tags.iter().map(|tag| (*tag).to_string()));
    task::add_task(
        runtime,
        TaskAddParams {
            title: "Breaking stable-tier API change".to_string(),
            description: "Remove a public helper from a stable-tier crate.".to_string(),
            acceptance_criteria: vec!["The deprecated helper is removed.".to_string()],
            tags,
            plan: "Edit README.md.".to_string(),
            context_files: vec!["file:README.md".to_string()],
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .expect("add tagged proposal")
}

#[test]
fn stable_tier_breaking_tag_holds_auto_drain_even_when_pilot_is_clean() {
    let workspace = workspace(None);
    write_stable_tier_architecture_guide(&workspace);
    let runtime = &workspace.runtime;
    let task = stable_tier_tagged_proposal(runtime, &[]);

    // Auto-drain selection holds the tagged proposal immediately.
    let select_drain = running(
        runtime,
        "workspace_auto_pipeline",
        json!({"approve_proposed": true}),
    );
    let selected = action(
        runtime,
        "select_proposed_approvals",
        json!({
            "approve_proposed": true,
            "run_id": select_drain,
        }),
    );
    assert_eq!(selected["candidate_count"], 0, "{selected}");
    assert_eq!(
        selected["held_by_reason"]["stable_tier_breaking"], 1,
        "{selected}"
    );
    let held_detail = selected["held"][0]["detail"].as_str().expect("hold detail");
    assert!(held_detail.contains("ARCHITECTURE.md"), "{held_detail}");
    assert!(held_detail.contains("Stability tiers"), "{held_detail}");
    assert!(
        held_detail.contains("task-pilot-admission: clear"),
        "{held_detail}"
    );

    // Even when a clean, warning-free pilot assessment applies under drain
    // authority, admission holds the tagged proposal.
    let (drain, pilot) = drain_with_pilot(runtime, &task.id);
    let applied = pilot_with_race(&workspace, &task, &drain, &pilot, None);
    let decision = &applied["drain_approval"][0];
    assert_eq!(
        decision["decision"], "withhold",
        "tagged stable-tier-breaking proposal must not promote: {decision}"
    );
    assert_eq!(
        decision["classification"], "stable_tier_breaking",
        "hold must name stable_tier_breaking: {decision}"
    );
    assert!(
        decision["evidence"].as_str().is_some_and(
            |text| text.contains("ARCHITECTURE.md") && text.contains("Stability tiers")
        ),
        "hold evidence must name ARCHITECTURE.md and the rule: {decision}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .expect("task")
            .status,
        TaskStatus::Proposed
    );
    assert_eq!(approvals(runtime, &task), 0);

    // Editing the task text does not release the hold.
    task::update_task_as_human(
        runtime,
        &task.id,
        TaskUpdateParams {
            description: Some("Clarified description: clearly additive change.".to_string()),
            acceptance_criteria: Some(vec!["Updated criterion text.".to_string()]),
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .expect("edit text");
    assert!(
        matches!(
            app::task::pilot::pilot_admission_hold(runtime.host(), &task.id).expect("hold check"),
            Some(PilotAdmissionHold::StableTierBreaking(_))
        ),
        "editing description/criteria must not release stable-tier-breaking hold"
    );

    // Tasks already in backlog are not retroactively held.
    let backlog_task = task::add_task(
        runtime,
        TaskAddParams {
            title: "Already approved stable-tier task".to_string(),
            description: "Already in backlog.".to_string(),
            acceptance_criteria: vec!["Done.".to_string()],
            tags: vec!["stable-tier-breaking".to_string()],
            context_files: vec!["file:README.md".to_string()],
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .expect("add backlog task");
    assert!(
        app::task::pilot::pilot_admission_hold(runtime.host(), &backlog_task.id)
            .expect("backlog hold check")
            .is_none(),
        "backlog tasks must not be retroactively held"
    );

    // A workspace without a stable-tier sign-off rule in its guide does not
    // hold a `stable-tier-breaking` proposal.
    let no_rule_ws = super::persist::workspace(None);
    let no_rule_rt = &no_rule_ws.runtime;
    let no_rule_task = stable_tier_tagged_proposal(no_rule_rt, &[]);
    let (no_rule_drain, no_rule_pilot) = drain_with_pilot(no_rule_rt, &no_rule_task.id);
    let no_rule_applied = pilot_with_race(
        &no_rule_ws,
        &no_rule_task,
        &no_rule_drain,
        &no_rule_pilot,
        None,
    );
    assert_eq!(
        no_rule_applied["drain_approval"][0]["decision"], "promote",
        "{no_rule_applied}"
    );
    assert_eq!(
        task::get_task(no_rule_rt.stored(), &no_rule_task.id)
            .expect("task")
            .status,
        TaskStatus::Backlog
    );
}

#[test]
fn stable_tier_breaking_hold_resolves_only_via_operator_sign_off_then_drain_promotes() {
    use crate::app::task::TaskRecords;
    use orbit_types::task::{PilotAdmissionOperatorRecord, PilotAdmissionVerdict, TaskDecision};

    let workspace = workspace(None);
    write_stable_tier_architecture_guide(&workspace);
    let runtime = &workspace.runtime;
    let task = stable_tier_tagged_proposal(runtime, &[]);

    assert!(
        pilot::has_resolvable_pilot_admission_hold(runtime.host(), &task.id)
            .expect("resolvable check"),
        "stable-tier-breaking hold must be resolvable even before pilot runs"
    );

    // Free-text human comment cannot resolve the hold.
    task::update_task_as_human(
        runtime,
        &task.id,
        TaskUpdateParams {
            comment: Some("Owner signed off on this stable-tier breaking change.".into()),
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .expect("free-text comment");
    assert!(
        matches!(
            pilot::pilot_admission_hold(runtime.host(), &task.id).expect("hold"),
            Some(PilotAdmissionHold::StableTierBreaking(_))
        ),
        "free-text comment must not release the hold"
    );

    // `evaluated` verdict does not resolve the hold.
    task::update_task_as_human(
        runtime,
        &task.id,
        TaskUpdateParams {
            comment: Some("task-pilot-admission: evaluated\nLooked at it.".into()),
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .expect("evaluated comment");
    assert!(
        matches!(
            pilot::pilot_admission_hold(runtime.host(), &task.id).expect("hold"),
            Some(PilotAdmissionHold::StableTierBreaking(_))
        ),
        "`evaluated` must not release the hold"
    );

    let sign_off_record = PilotAdmissionOperatorRecord::from_verdict(
        PilotAdmissionVerdict::Clear,
        "Owner sign-off for breaking stable-tier change.",
    )
    .expect("record");

    // Agent, system, pilot, program and unidentified actors cannot resolve the
    // hold through the human sign-off entry point or their own update paths.
    for non_human in [
        "codex",
        "claude",
        "system",
        "task-pilot",
        "unidentified",
        "program:weekly-drain",
    ] {
        let error =
            record_pilot_admission_as_human(runtime, &task.id, &sign_off_record, non_human.into())
                .expect_err("non-human actor must be refused");
        assert!(
            matches!(error, orbit_common::OrbitError::PolicyDenied(_)),
            "{non_human}: {error}"
        );
    }
    task::update_task_with_identity(
        runtime,
        &task.id,
        TaskUpdateParams {
            comment: Some(sign_off_record.comment()),
            ..Default::default()
        },
        Some("codex".into()),
        Some("gpt-5.3-codex".into()),
    )
    .expect("agent comment");
    task::update_task_as_system(
        runtime,
        &task.id,
        TaskUpdateParams {
            comment: Some(sign_off_record.comment()),
            ..Default::default()
        },
        None,
    )
    .expect("system comment");
    // Even a directly forged history entry attributed to task-pilot, system or
    // an agent must not satisfy the hold.
    for forged_by in ["codex", "system", "task-pilot"] {
        runtime
            .stored()
            .stores()
            .task_records()
            .update(
                &task.id,
                TaskRecordUpdateParams {
                    actor: forged_by.into(),
                    append_history: vec![
                        TaskHistoryEntry::new(
                            Utc::now(),
                            forged_by,
                            "stable_tier_breaking_resolved",
                        )
                        .with_decision(Some(
                            TaskDecision::PilotAdmission {
                                operation_id: String::new(),
                                verdict: PilotAdmissionVerdict::Clear,
                                hold: Some(json!({ "guide_file": "ARCHITECTURE.md" })),
                            },
                        )),
                    ],
                    ..Default::default()
                },
            )
            .expect("append forged entry");
    }
    assert!(
        matches!(
            pilot::pilot_admission_hold(runtime.host(), &task.id).expect("hold"),
            Some(PilotAdmissionHold::StableTierBreaking(_))
        ),
        "agent, system and pilot actors must leave the task held"
    );

    // First drain withholds the task before operator sign-off.
    let (drain1, pilot1) = drain_with_pilot(runtime, &task.id);
    let applied1 = pilot_with_race(&workspace, &task, &drain1, &pilot1, None);
    runtime
        .stored()
        .stores()
        .jobs()
        .finalize_job_run(&pilot1, JobRunState::Success, Utc::now(), None)
        .expect("finish pilot1");
    assert_eq!(applied1["drain_approval"][0]["decision"], "withhold");
    assert_eq!(
        applied1["drain_approval"][0]["classification"],
        "stable_tier_breaking"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .expect("task")
            .status,
        TaskStatus::Proposed
    );

    // Operator-attributed typed sign-off resolves the hold.
    record_pilot_admission_as_human(runtime, &task.id, &sign_off_record, "human:daniel".into())
        .expect("operator sign-off");
    assert!(
        pilot::pilot_admission_hold(runtime.host(), &task.id)
            .expect("hold after sign-off")
            .is_none(),
        "operator typed sign-off must release the hold"
    );

    // Next drain selects and promotes the task.
    let drain2 = running(
        runtime,
        "workspace_auto_pipeline",
        json!({"approve_proposed": true}),
    );
    let selected = action(
        runtime,
        "select_proposed_approvals",
        json!({
            "approve_proposed": true,
            "run_id": drain2,
        }),
    );
    assert_eq!(selected["task_ids"], json!([task.id]), "{selected}");

    let (drain3, pilot3) = drain_with_pilot(runtime, &task.id);
    let current = task::get_task(runtime.stored(), &task.id).expect("current task");
    let applied3 = pilot_with_race(&workspace, &current, &drain3, &pilot3, None);
    assert_eq!(
        applied3["drain_approval"][0]["decision"], "promote",
        "{applied3}"
    );
    assert_eq!(
        applied3["drain_approval"][0]["approved"], true,
        "{applied3}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .expect("task")
            .status,
        TaskStatus::Backlog
    );
    assert_eq!(approvals(runtime, &task), 1);
    let approved_entry = task::get_task_history(runtime.stored(), &task.id)
        .expect("history")
        .into_iter()
        .find(|entry| entry.event == "proposal_approved")
        .expect("drain proposal_approved entry");
    assert_eq!(approved_entry.by, "program:drain");
    assert_eq!(
        approved_entry.actor.as_deref().map(|a| a.actor_kind),
        Some(orbit_types::identity::RecordActorKind::Routine)
    );
}

#[test]
fn stable_tier_breaking_tag_removal_releases_hold_and_untagged_keeps_pilot_behaviour() {
    if crate::runtime::run_isolated_test(
        "app::task::pilot::tests::drain_promotion::stable_tier_breaking_tag_removal_releases_hold_and_untagged_keeps_pilot_behaviour",
    ) {
        return;
    }
    let workspace = workspace(None);
    write_stable_tier_architecture_guide(&workspace);
    let runtime = &workspace.runtime;

    // 1. Removing the tag while the hold stands requires an operator; once an
    // operator removes it, the hold releases so the next drain promotes it.
    let tagged = stable_tier_tagged_proposal(runtime, &[]);
    assert!(matches!(
        task::pilot::pilot_admission_hold(runtime.host(), &tagged.id).expect("hold"),
        Some(PilotAdmissionHold::StableTierBreaking(_))
    ));
    assert_stable_tier_breaking_tag_removal_requires_operator(runtime);
    assert_stable_tier_breaking_status_moves_require_operator(runtime);
    task::update_task_as_human(
        runtime,
        &tagged.id,
        TaskUpdateParams {
            tags: Some(Vec::new()),
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .expect("remove stable-tier-breaking tag");
    assert!(
        task::pilot::pilot_admission_hold(runtime.host(), &tagged.id)
            .expect("hold after tag removal")
            .is_none(),
        "removing the tag must release the hold"
    );
    let (drain, pilot) = drain_with_pilot(runtime, &tagged.id);
    let refreshed = task::get_task(runtime.stored(), &tagged.id).expect("refreshed");
    let applied = pilot_with_race(&workspace, &refreshed, &drain, &pilot, None);
    assert_eq!(
        applied["drain_approval"][0]["decision"], "promote",
        "{applied}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &tagged.id)
            .expect("task")
            .status,
        TaskStatus::Backlog
    );

    // 2. Untagged task with additive prose and clean pilot promotes as before.
    let additive = task::add_task(
        runtime,
        TaskAddParams {
            title: "Additive helper on stable crate".to_string(),
            description: "Clearly additive new helper in a stable-tier crate.".to_string(),
            acceptance_criteria: vec!["New helper exists.".to_string()],
            plan: "Edit README.md.".to_string(),
            context_files: vec!["file:README.md".to_string()],
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .expect("add untagged additive task");
    let (drain_add, pilot_add) = drain_with_pilot(runtime, &additive.id);
    let applied_add = pilot_with_race(&workspace, &additive, &drain_add, &pilot_add, None);
    assert_eq!(
        applied_add["drain_approval"][0]["decision"], "promote",
        "{applied_add}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &additive.id)
            .expect("task")
            .status,
        TaskStatus::Backlog
    );

    // 3. Untagged task where the pilot raises a holding stable-tier warning is
    // still held as `warnings`.
    let prose_break = task::add_task(
        runtime,
        TaskAddParams {
            title: "Prose-declared stable break".to_string(),
            description: "Removes a public type from stable-tier orbit-types.".to_string(),
            acceptance_criteria: vec!["Type is removed.".to_string()],
            plan: "Edit README.md.".to_string(),
            context_files: vec!["file:README.md".to_string()],
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .expect("add untagged breaking task");
    let (drain_warn, pilot_warn) = drain_with_pilot(runtime, &prose_break.id);
    let applied_warn = pilot_with_findings(
        &workspace,
        &prose_break,
        &drain_warn,
        &pilot_warn,
        None,
        json!({
            "utility_warnings": [{
                "text": "ARCHITECTURE.md Stability tiers requires owner sign-off for \
                         breaking changes to stable-tier crates.",
                "holds_promotion": true,
            }],
        }),
    );
    assert_eq!(
        applied_warn["drain_approval"][0]["decision"], "withhold",
        "{applied_warn}"
    );
    assert_eq!(
        applied_warn["drain_approval"][0]["classification"], "warnings",
        "{applied_warn}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &prose_break.id)
            .expect("task")
            .status,
        TaskStatus::Proposed
    );
}

#[test]
fn resident_promote_held_respects_stable_tier_breaking_hold() {
    use orbit_common::governance::task::TaskVerb;
    use orbit_tools::OrbitBuiltinAction;
    use orbit_types::task::{PilotAdmissionOperatorRecord, PilotAdmissionVerdict};

    let workspace = workspace(None);
    write_stable_tier_architecture_guide(&workspace);
    let runtime = &workspace.runtime;
    let tool_host = resident_promotion_tool_host(&workspace);

    let held = stable_tier_tagged_proposal(runtime, &[NO_AUTO_APPROVE_TAG]);
    let applied = pilot_without_promotion(&workspace, &held, json!({}));
    assert_eq!(applied["status"], "succeeded", "{applied}");

    // Resident `promote_held` cannot promote while unsigned.
    let error = resident_task_update(tool_host.as_ref(), &held.id)
        .expect_err("stable-tier-breaking must refuse promote_held");
    let message = error.to_string();
    assert!(
        message.contains("resident_held_promotion_refused"),
        "{message}"
    );
    assert!(message.contains("ARCHITECTURE.md"), "{message}");
    assert_eq!(
        task::get_task(runtime.stored(), &held.id)
            .expect("task")
            .status,
        TaskStatus::Proposed
    );

    // Resident cannot strip `stable-tier-breaking` to bypass the hold.
    let strip_error = tool_host
        .execute(
            OrbitBuiltinAction::Task(TaskVerb::Update),
            json!({"id": held.id, "tags": [NO_AUTO_APPROVE_TAG]}),
            Some("codex".into()),
            None,
            None,
        )
        .expect_err("resident must not strip stable-tier-breaking");
    assert!(
        strip_error
            .to_string()
            .contains("resident_held_promotion_refused"),
        "{strip_error}"
    );

    // After operator typed sign-off, resident `promote_held` promotes it.
    let sign_off = PilotAdmissionOperatorRecord::from_verdict(
        PilotAdmissionVerdict::ApproveAnyway,
        "Owner sign-off granted for breaking change.",
    )
    .expect("sign-off record");
    record_pilot_admission_as_human(runtime, &held.id, &sign_off, "human:daniel".into())
        .expect("operator sign-off");

    let response = resident_task_update(tool_host.as_ref(), &held.id)
        .expect("promote_held must succeed after operator sign-off");
    assert_eq!(response["status"], "backlog", "{response}");
    assert_eq!(
        task::get_task(runtime.stored(), &held.id)
            .expect("task")
            .status,
        TaskStatus::Backlog
    );
}

#[test]
fn stable_tier_breaking_added_before_approval_lock_holds_drain_approval() {
    let workspace = workspace(None);
    write_stable_tier_architecture_guide(&workspace);
    let runtime = &workspace.runtime;
    let task = qualifying_task(runtime);
    let (drain, pilot) = drain_with_pilot(runtime, &task.id);
    let applied = pilot_with_race(
        &workspace,
        &task,
        &drain,
        &pilot,
        Some(Box::new(|runtime, task_id| {
            task::update_task_as_human(
                runtime,
                task_id,
                TaskUpdateParams {
                    tags: Some(vec!["stable-tier-breaking".to_string()]),
                    ..Default::default()
                },
                "human:daniel".into(),
            )
            .expect("add stable-tier-breaking tag before lock");
        })),
    );
    let decision = &applied["drain_approval"][0];
    assert_eq!(decision["decision"], "withhold", "{decision}");
    assert_eq!(
        decision["classification"], "stable_tier_breaking",
        "{decision}"
    );
    assert_eq!(decision["approved"], false, "{decision}");
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .expect("task")
            .status,
        TaskStatus::Proposed
    );
}

fn assert_stable_tier_breaking_tag_removal_requires_operator(runtime: &Run) {
    use orbit_types::task::{PilotAdmissionOperatorRecord, PilotAdmissionVerdict, TaskPriority};
    use orbit_types::tool::{McpCapability, ToolSessionContext};

    let task = stable_tier_tagged_proposal(runtime, &[]);
    assert!(matches!(
        pilot::pilot_admission_hold(runtime.host(), &task.id).expect("hold"),
        Some(PilotAdmissionHold::StableTierBreaking(_))
    ));

    // Named agents and models outside a resident cycle cannot remove the tag
    // while the hold stands; the whole update is refused atomically.
    for (agent, model) in [
        (Some("codex".to_string()), None),
        (Some("claude".to_string()), None),
        (None, Some("gpt-5.3-codex".to_string())),
    ] {
        let error = task::update_task_with_identity(
            runtime,
            &task.id,
            TaskUpdateParams {
                tags: Some(Vec::new()),
                priority: Some(TaskPriority::High),
                ..Default::default()
            },
            agent,
            model,
        )
        .expect_err("agent identity must not remove stable-tier-breaking from a held proposal");
        assert!(
            matches!(error, orbit_common::OrbitError::CapabilityDenied(_)),
            "{error}"
        );
        let stored = task::get_task(runtime.stored(), &task.id).expect("task");
        assert_eq!(stored.tags, vec!["stable-tier-breaking"]);
        assert_eq!(stored.priority, task.priority);
        assert!(matches!(
            pilot::pilot_admission_hold(runtime.host(), &task.id).expect("hold"),
            Some(PilotAdmissionHold::StableTierBreaking(_))
        ));
    }

    // The registered `orbit.task.update` tool surface refuses tag removal while
    // the hold stands, whether an agent is named or omitted.
    for (agent, model) in [(Some("codex".to_string()), None), (None, None)] {
        let error = execute_tool_command_dispatch_with_session_context(
            runtime,
            "orbit.task.update",
            json!({"id": task.id, "tags": []}),
            agent,
            model,
            ToolEntryPoint::Mcp,
            ToolSessionContext {
                effective_capabilities: [McpCapability::Agent].into(),
                ..Default::default()
            },
        )
        .expect_err("tool surface must not remove stable-tier-breaking from a held proposal");
        assert!(
            matches!(error, orbit_common::OrbitError::CapabilityDenied(_)),
            "{error}"
        );
    }

    // System writers cannot strip the tag while the hold stands either.
    let system_error = task::update_task_as_system(
        runtime,
        &task.id,
        TaskUpdateParams {
            tags: Some(Vec::new()),
            ..Default::default()
        },
        None,
    )
    .expect_err("system writer must not remove stable-tier-breaking from a held proposal");
    assert!(
        matches!(system_error, orbit_common::OrbitError::CapabilityDenied(_)),
        "{system_error}"
    );
    assert!(matches!(
        pilot::pilot_admission_hold(runtime.host(), &task.id).expect("hold"),
        Some(PilotAdmissionHold::StableTierBreaking(_))
    ));

    // Keeping `stable-tier-breaking` while editing other tags stays allowed.
    let updated = task::update_task_with_identity(
        runtime,
        &task.id,
        TaskUpdateParams {
            tags: Some(vec!["stable-tier-breaking".into(), "docs".into()]),
            ..Default::default()
        },
        Some("codex".into()),
        None,
    )
    .expect("keeping stable-tier-breaking while adding another tag is allowed");
    assert_eq!(updated.tags, vec!["stable-tier-breaking", "docs"]);
    assert!(matches!(
        pilot::pilot_admission_hold(runtime.host(), &task.id).expect("hold"),
        Some(PilotAdmissionHold::StableTierBreaking(_))
    ));

    // A human operator can remove the tag via the CLI operator path and release
    // the hold.
    let cli_released = task::update_task_with_identity(
        runtime,
        &task.id,
        TaskUpdateParams {
            tags: Some(vec!["docs".into()]),
            ..Default::default()
        },
        None,
        None,
    )
    .expect("operator CLI update must be able to remove stable-tier-breaking");
    assert_eq!(cli_released.tags, vec!["docs"]);
    assert!(
        pilot::pilot_admission_hold(runtime.host(), &task.id)
            .expect("hold after CLI operator tag removal")
            .is_none()
    );

    // Once an operator signs off (so the hold no longer stands), or when a task
    // is already in backlog or in a workspace with no stable-tier rule, an
    // agent may edit tags freely.
    let signed_off = stable_tier_tagged_proposal(runtime, &[]);
    let sign_off = PilotAdmissionOperatorRecord::from_verdict(
        PilotAdmissionVerdict::Clear,
        "Owner sign-off granted.",
    )
    .expect("record");
    record_pilot_admission_as_human(runtime, &signed_off.id, &sign_off, "human:daniel".into())
        .expect("operator sign-off");
    assert!(
        pilot::pilot_admission_hold(runtime.host(), &signed_off.id)
            .expect("hold after sign-off")
            .is_none()
    );
    let after_sign_off = task::update_task_with_identity(
        runtime,
        &signed_off.id,
        TaskUpdateParams {
            tags: Some(Vec::new()),
            ..Default::default()
        },
        Some("codex".into()),
        None,
    )
    .expect("agent may remove tag once hold is resolved by operator sign-off");
    assert!(after_sign_off.tags.is_empty());

    let backlog_task = task::add_task(
        runtime,
        TaskAddParams {
            title: "Already in backlog".into(),
            description: "Not held.".into(),
            acceptance_criteria: vec!["Done.".into()],
            tags: vec!["stable-tier-breaking".into()],
            context_files: vec!["file:README.md".into()],
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .expect("add backlog task");
    let backlog_updated = task::update_task_with_identity(
        runtime,
        &backlog_task.id,
        TaskUpdateParams {
            tags: Some(Vec::new()),
            ..Default::default()
        },
        Some("codex".into()),
        None,
    )
    .expect("agent may remove tag on a non-held backlog task");
    assert!(backlog_updated.tags.is_empty());

    let no_rule_ws = super::persist::workspace(None);
    let no_rule_task = stable_tier_tagged_proposal(&no_rule_ws.runtime, &[]);
    let no_rule_updated = task::update_task_with_identity(
        &no_rule_ws.runtime,
        &no_rule_task.id,
        TaskUpdateParams {
            tags: Some(Vec::new()),
            ..Default::default()
        },
        Some("codex".into()),
        None,
    )
    .expect("agent may remove tag when workspace has no stable-tier sign-off rule");
    assert!(no_rule_updated.tags.is_empty());
}

fn assert_stable_tier_breaking_status_moves_require_operator(runtime: &Run) {
    use orbit_types::task::{PilotAdmissionOperatorRecord, PilotAdmissionVerdict};
    use orbit_types::tool::{McpCapability, ToolSessionContext};

    let held = stable_tier_tagged_proposal(runtime, &[]);
    let to_status = |status| TaskUpdateParams {
        status: Some(status),
        ..Default::default()
    };
    let tool_update = |input: Value, agent: Option<String>| {
        execute_tool_command_dispatch_with_session_context(
            runtime,
            "orbit.task.update",
            input,
            agent,
            None,
            ToolEntryPoint::Mcp,
            ToolSessionContext {
                effective_capabilities: [McpCapability::Agent].into(),
                ..Default::default()
            },
        )
    };
    let assert_refused = |result: Result<(), orbit_common::OrbitError>, route: &str| {
        let error = result.expect_err(route);
        assert!(
            matches!(error, orbit_common::OrbitError::CapabilityDenied(_)),
            "{route}: {error}"
        );
    };

    // No non-operator writer moves a held proposal toward work: ordinary
    // updates, the tool surface (whose `in-progress` is the start body), system
    // writers and approval.
    for (status, name) in [
        (TaskStatus::Backlog, "backlog"),
        (TaskStatus::InProgress, "in-progress"),
        (TaskStatus::Someday, "someday"),
        (TaskStatus::Blocked, "blocked"),
    ] {
        assert_refused(
            task::update_task_with_identity(
                runtime,
                &held.id,
                to_status(status),
                Some("codex".into()),
                None,
            )
            .map(drop),
            name,
        );
        for agent in [Some("codex".to_string()), None] {
            assert_refused(
                tool_update(json!({"id": held.id, "status": name}), agent).map(drop),
                name,
            );
        }
        assert_refused(
            task::update_task_as_system(runtime, &held.id, to_status(status), None).map(drop),
            name,
        );
    }
    // A caller that names nobody is no operator until its surface proves it.
    for agent in [Some("codex".to_string()), None] {
        let identity = task::TaskUpdateIdentity {
            agent,
            ..Default::default()
        };
        assert_refused(
            task::approve_task_screened(runtime, &held.id, None, None, None, identity).map(drop),
            "approve",
        );
    }
    let stored = task::get_task(runtime.stored(), &held.id).expect("task");
    assert_eq!(stored.status, TaskStatus::Proposed);

    // Rejecting stays open, but reopening the rejected proposal, with or without
    // its tag, is not a way around the hold.
    task::update_task_with_identity(
        runtime,
        &held.id,
        to_status(TaskStatus::Rejected),
        Some("codex".into()),
        None,
    )
    .expect("an agent may reject a held proposal");
    for edit in [
        to_status(TaskStatus::Backlog),
        to_status(TaskStatus::InProgress),
        TaskUpdateParams {
            tags: Some(Vec::new()),
            ..Default::default()
        },
    ] {
        assert_refused(
            task::update_task_with_identity(runtime, &held.id, edit, Some("codex".into()), None)
                .map(drop),
            "reopen rejected proposal",
        );
    }
    let reopened = task::update_task_with_identity(
        runtime,
        &held.id,
        to_status(TaskStatus::Backlog),
        None,
        None,
    )
    .expect("an operator may reopen it");
    assert_eq!(reopened.status, TaskStatus::Backlog);

    // Sign-off releases the hold, and an unheld proposal was never held.
    let signed_off = stable_tier_tagged_proposal(runtime, &[]);
    let sign_off = PilotAdmissionOperatorRecord::from_verdict(
        PilotAdmissionVerdict::Clear,
        "Owner sign-off granted.",
    )
    .expect("record");
    record_pilot_admission_as_human(runtime, &signed_off.id, &sign_off, "human:daniel".into())
        .expect("operator sign-off");
    tool_update(
        json!({"id": signed_off.id, "status": "backlog"}),
        Some("codex".into()),
    )
    .expect("agent may approve after sign-off");
    assert_eq!(
        task::get_task(runtime.stored(), &signed_off.id)
            .expect("task")
            .status,
        TaskStatus::Backlog
    );
    let untagged = qualifying_task(runtime);
    let approved = task::approve_task_screened(
        runtime,
        &untagged.id,
        None,
        None,
        None,
        task::TaskUpdateIdentity {
            operator: true,
            ..Default::default()
        },
    )
    .expect("operator approves a task with no hold");
    assert_eq!(
        task::get_task(runtime.stored(), &untagged.id)
            .expect("task")
            .status,
        TaskStatus::Backlog,
        "{:?}",
        approved.warnings
    );
}

//! Decision request rejection, supersession, scope disclosure and reuse scenarios.

use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_core::runtime::workspace::catalog::{
    FederatedWorkspaceTarget, WorkspaceCatalog, WorkspaceScope,
};
use orbit_engine::RunLifecycle;
use orbit_types::task::{DecisionRequestState, TaskArtifact};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::telemetry::incident::{FailureClass, classify_failure};
use serde_json::{Value, json};
use std::sync::Arc;

use super::support::{CONFIG, QUOTE, call, mandate, operator, orchestrator, runtime_at, show};

pub(super) fn rejected_or_superseded_requests_change_nothing() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, _) = mandate(&runtime, "2030-01-01T00:00:00Z");
    let raise = |right: &str| {
        call(
            &runtime,
            "orbit.resident.grant",
            json!({"task_id": id, "add": [right], "quote": QUOTE, "model": "claude"}),
            &orchestrator(),
        )
        .unwrap()["request"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let rejected = raise("merge");
    task::answer_decision_request_as_human(
        &runtime,
        &rejected,
        "reject",
        None,
        "human:daniel".into(),
        None,
    )
    .unwrap();
    assert_eq!(show(&runtime, &id)["authority"]["revision"], 0);

    let stale = raise("promote");
    let direct = call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": id, "add": ["dispatch"]}),
        &operator(),
    )
    .unwrap();
    assert_eq!(direct["outcome"], "granted");
    assert_eq!(direct["authority"]["granted"][0]["via"], "operator");
    let error = task::answer_decision_request_as_human(
        &runtime,
        &stale,
        "grant",
        None,
        "human:daniel".into(),
        None,
    )
    .expect_err("a request the authority moved past is superseded");
    assert!(error.to_string().contains("superseded"), "{error}");
    assert_eq!(
        show(&runtime, &id)["authority"]["rights"],
        json!(["dispatch"])
    );
}

pub(super) fn stopped_mandate_refuses_pending_grant_but_allows_rejection() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, _) = mandate(&runtime, "2030-01-01T00:00:00Z");
    let raise = |right| {
        call(
            &runtime,
            "orbit.resident.grant",
            json!({"task_id": id, "add": [right], "quote": QUOTE, "model": "claude"}),
            &orchestrator(),
        )
        .unwrap()["request"]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let grant = raise("dispatch");
    let reject = raise("merge");
    call(
        &runtime,
        "orbit.resident.control",
        json!({"task_id": id, "action": "stop", "reason": "Finished"}),
        &operator(),
    )
    .unwrap();
    let before = show(&runtime, &id)["authority"].clone();
    let error = task::answer_decision_request_as_human(
        &runtime,
        &grant,
        "grant",
        None,
        "human:daniel".into(),
        None,
    )
    .expect_err("a pending answer cannot widen a stopped mandate");
    assert!(error.to_string().contains("ended"), "{error}");
    assert_eq!(show(&runtime, &id)["authority"], before);
    task::answer_decision_request_as_human(
        &runtime,
        &reject,
        "reject",
        None,
        "human:daniel".into(),
        None,
    )
    .unwrap();
    assert_eq!(show(&runtime, &id)["authority"], before);
}

pub(super) fn widening_request_shows_all_newly_effective_combinations() {
    struct TwoWorkspaces {
        targets: Vec<FederatedWorkspaceTarget>,
        runtimes: Vec<Run>,
    }

    impl WorkspaceCatalog for TwoWorkspaces {
        fn resolve_scope(
            &self,
            scope: &WorkspaceScope,
        ) -> Result<Vec<FederatedWorkspaceTarget>, OrbitError> {
            Ok(match scope {
                WorkspaceScope::Selectors(selectors) => self
                    .targets
                    .iter()
                    .filter(|target| {
                        selectors.iter().any(|selector| {
                            selector == &target.workspace_id || selector == &target.name
                        })
                    })
                    .cloned()
                    .collect(),
                _ => self.targets.clone(),
            })
        }

        fn open(
            &self,
            target: &FederatedWorkspaceTarget,
        ) -> Result<orbit_runtime::Stored, OrbitError> {
            let index = self
                .targets
                .iter()
                .position(|known| known.workspace_id == target.workspace_id)
                .unwrap();
            Ok(self.runtimes[index].stored().clone())
        }
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime_a = runtime_at(root.path());
    let global_b = root.path().join("home-b/.orbit");
    let orbit_b = root.path().join("repo-b/.orbit");
    std::fs::create_dir_all(&global_b).unwrap();
    std::fs::create_dir_all(&orbit_b).unwrap();
    std::fs::write(orbit_b.join("config.toml"), CONFIG).unwrap();
    let runtime_b = orbit_core::composition::from_roots(&global_b, &orbit_b).unwrap();
    let ws_a = runtime_a.base().workspace_id().unwrap();
    let ws_b = runtime_b.base().workspace_id().unwrap();
    assert_ne!(ws_a, ws_b);

    let catalog = Arc::new(TwoWorkspaces {
        targets: vec![
            FederatedWorkspaceTarget {
                workspace_id: ws_a.clone(),
                name: runtime_a.base().workspace_label(),
                repo_root: root.path().join("repo"),
            },
            FederatedWorkspaceTarget {
                workspace_id: ws_b.clone(),
                name: "repo-b".into(),
                repo_root: root.path().join("repo-b"),
            },
        ],
        runtimes: vec![runtime_a.clone(), runtime_b],
    });
    let runtime = orbit_core::runtime::with_workspace_catalog(runtime_a, catalog);

    let new_two_ws_mandate = |title: &str| {
        let id = task::add_task(
            &runtime,
            TaskAddParams {
                title: title.into(),
                tags: vec!["resident".into()],
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string();
        let body = json!({
            "schema": "resident.mandate/v1",
            "goal": "Cover both workspaces",
            "exit_criteria": ["Done"],
            "deadline": "2030-01-01T00:00:00Z",
            "workspaces": [ws_a, ws_b],
            "crew": "sol",
            "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
        });
        task::update_task_as_human(
            &runtime,
            &id,
            TaskUpdateParams {
                upsert_artifacts: vec![TaskArtifact::from_text(
                    "resident/mandate.json",
                    body.to_string(),
                )],
                ..Default::default()
            },
            "human:daniel".into(),
        )
        .unwrap();
        id
    };

    // 1. Mixed widening of nonempty authority: holds `dispatch` in `ws_a`,
    //    requests `promote` and `ws_b`. Approval grants `promote` in both
    //    `ws_a` and `ws_b` AND existing `dispatch` in `ws_b`.
    let mixed_id = new_two_ws_mandate("Mixed widening scope");
    call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": mixed_id, "add": ["dispatch"], "workspaces": [ws_a]}),
        &operator(),
    )
    .unwrap();
    let raised = call(
        &runtime,
        "orbit.resident.grant",
        json!({
            "task_id": mixed_id,
            "add": ["promote"],
            "workspaces": [ws_b],
            "quote": "allow promote and workspace B",
            "model": "claude"
        }),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(raised["outcome"], "requested");
    let question = raised["request"]["summary"].as_str().unwrap();
    assert_eq!(
        question,
        format!(
            "Grant promote in {ws_a}, {ws_b} and existing dispatch in {ws_b} to the resident for {mixed_id}?"
        )
    );
    let request_id = raised["request"]["id"].as_str().unwrap().to_string();
    task::answer_decision_request_as_human(
        &runtime,
        &request_id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let effective = &show(&runtime, &mixed_id)["effective_authority"];
    assert_eq!(effective["rights"], json!(["dispatch", "promote"]));
    assert_eq!(effective["workspaces"], json!([ws_a, ws_b]));

    // A stored workspace may be dormant when a right is requested, then
    // restored without changing the authority revision.
    let dormant_id = new_two_ws_mandate("Dormant workspace scope");
    call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": dormant_id, "add": ["dispatch"], "workspaces": [ws_a, ws_b]}),
        &operator(),
    )
    .unwrap();
    let edit_mandate = |workspaces: Value| {
        let body = json!({
            "schema": "resident.mandate/v1", "goal": "Cover workspaces",
            "exit_criteria": ["Done"], "deadline": "2030-01-01T00:00:00Z",
            "workspaces": workspaces, "crew": "sol",
            "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
        });
        task::update_task_as_human(
            &runtime,
            &dormant_id,
            TaskUpdateParams {
                upsert_artifacts: vec![TaskArtifact::from_text(
                    "resident/mandate.json",
                    body.to_string(),
                )],
                ..Default::default()
            },
            "human:daniel".into(),
        )
        .unwrap();
    };
    edit_mandate(json!([ws_a]));
    let ask = json!({
        "task_id": dormant_id, "add": ["promote"],
        "quote": "allow promotion", "model": "claude"
    });
    let first = call(
        &runtime,
        "orbit.resident.grant",
        ask.clone(),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(
        first["request"]["summary"],
        format!("Grant promote in {ws_a}, {ws_b} to the resident for {dormant_id}?")
    );
    let first_id = first["request"]["id"].as_str().unwrap();

    // Seed the question persisted by the old implementation and verify it
    // cannot be approved or reused even after the mandate is restored.
    let mut legacy = task::get_task_decision_requests(&runtime, &dormant_id)
        .unwrap()
        .into_iter()
        .find(|request| request.id == first_id)
        .unwrap();
    task::answer_decision_request_as_human(
        &runtime,
        first_id,
        "reject",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    legacy.id = format!("{first_id}-legacy");
    legacy.summary = Some(format!(
        "Grant promote in {ws_a} to the resident for {dormant_id}?"
    ));
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &dormant_id,
            orbit_engine::TaskAutomationUpdate {
                append_history: vec![legacy.history_entry("codex")],
                ..Default::default()
            },
        )
        .unwrap();
    let renewed = call(
        &runtime,
        "orbit.resident.grant",
        ask.clone(),
        &orchestrator(),
    )
    .unwrap();
    assert_ne!(renewed["request"]["id"], legacy.id);
    assert_eq!(renewed["request"]["summary"], first["request"]["summary"]);
    edit_mandate(json!([ws_a, ws_b]));
    let reused = call(&runtime, "orbit.resident.grant", ask, &orchestrator()).unwrap();
    assert_eq!(reused["deduplicated"], true);
    assert_eq!(reused["request"]["id"], renewed["request"]["id"]);
    let error = task::answer_decision_request_as_human(
        &runtime,
        &legacy.id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap_err();
    assert!(error.to_string().contains("does not disclose"), "{error}");
    assert_eq!(
        show(&runtime, &dormant_id)["effective_authority"]["rights"],
        json!(["dispatch"])
    );
    task::answer_decision_request_as_human(
        &runtime,
        renewed["request"]["id"].as_str().unwrap(),
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let effective = &show(&runtime, &dormant_id)["effective_authority"];
    assert_eq!(effective["rights"], json!(["dispatch", "promote"]));
    assert_eq!(effective["workspaces"], json!([ws_a, ws_b]));

    // 2. Rights-only widening: holds `dispatch`, `promote` in `ws_a`, `ws_b`,
    //    requests `recover`. Approval grants `recover` across both workspaces.
    let raised = call(
        &runtime,
        "orbit.resident.grant",
        json!({
            "task_id": mixed_id,
            "add": ["recover"],
            "quote": "allow recovery in covered workspaces",
            "model": "claude"
        }),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(
        raised["request"]["summary"].as_str().unwrap(),
        format!("Grant recover in {ws_a}, {ws_b} to the resident for {mixed_id}?")
    );
    let request_id = raised["request"]["id"].as_str().unwrap().to_string();
    task::answer_decision_request_as_human(
        &runtime,
        &request_id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let effective = &show(&runtime, &mixed_id)["effective_authority"];
    assert_eq!(
        effective["rights"],
        json!(["dispatch", "promote", "recover"])
    );
    assert_eq!(effective["workspaces"], json!([ws_a, ws_b]));

    // 3. Workspace-only widening of nonempty authority: holds `dispatch` in `ws_a`,
    //    requests `ws_b` only. Approval gives existing `dispatch` in `ws_b`.
    let ws_only_id = new_two_ws_mandate("Workspace-only widening scope");
    call(
        &runtime,
        "orbit.resident.grant",
        json!({"task_id": ws_only_id, "add": ["dispatch"], "workspaces": [ws_a]}),
        &operator(),
    )
    .unwrap();
    let raised = call(
        &runtime,
        "orbit.resident.grant",
        json!({
            "task_id": ws_only_id,
            "workspaces": [ws_b],
            "quote": "cover workspace B too",
            "model": "claude"
        }),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(
        raised["request"]["summary"].as_str().unwrap(),
        format!("Grant existing dispatch in {ws_b} to the resident for {ws_only_id}?")
    );
    let request_id = raised["request"]["id"].as_str().unwrap().to_string();
    task::answer_decision_request_as_human(
        &runtime,
        &request_id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let effective = &show(&runtime, &ws_only_id)["effective_authority"];
    assert_eq!(effective["rights"], json!(["dispatch"]));
    assert_eq!(effective["workspaces"], json!([ws_a, ws_b]));

    // 4. Workspace-only widening with no rights yet, followed by mixed widening
    //    adding a right and second workspace.
    let empty_id = new_two_ws_mandate("Empty then mixed widening scope");
    let raised = call(
        &runtime,
        "orbit.resident.grant",
        json!({
            "task_id": empty_id,
            "workspaces": [ws_a],
            "quote": "add workspace A first",
            "model": "claude"
        }),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(
        raised["request"]["summary"].as_str().unwrap(),
        format!("Grant no rights in {ws_a} to the resident for {empty_id}?")
    );
    let request_id = raised["request"]["id"].as_str().unwrap().to_string();
    task::answer_decision_request_as_human(
        &runtime,
        &request_id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let effective = &show(&runtime, &empty_id)["effective_authority"];
    assert_eq!(effective["rights"], json!([]));
    assert_eq!(effective["workspaces"], json!([ws_a]));

    let raised = call(
        &runtime,
        "orbit.resident.grant",
        json!({
            "task_id": empty_id,
            "add": ["dispatch"],
            "workspaces": [ws_b],
            "quote": "grant dispatch and workspace B",
            "model": "claude"
        }),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(
        raised["request"]["summary"].as_str().unwrap(),
        format!("Grant dispatch in {ws_a}, {ws_b} to the resident for {empty_id}?")
    );
    let request_id = raised["request"]["id"].as_str().unwrap().to_string();
    task::answer_decision_request_as_human(
        &runtime,
        &request_id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let effective = &show(&runtime, &empty_id)["effective_authority"];
    assert_eq!(effective["rights"], json!(["dispatch"]));
    assert_eq!(effective["workspaces"], json!([ws_a, ws_b]));
}

pub(super) fn grant_request_reuse_ignores_workspace_order() {
    struct TwoWorkspaces {
        targets: Vec<FederatedWorkspaceTarget>,
        runtimes: Vec<Run>,
    }

    impl WorkspaceCatalog for TwoWorkspaces {
        fn resolve_scope(
            &self,
            scope: &WorkspaceScope,
        ) -> Result<Vec<FederatedWorkspaceTarget>, OrbitError> {
            Ok(match scope {
                WorkspaceScope::Selectors(selectors) => self
                    .targets
                    .iter()
                    .filter(|target| {
                        selectors.iter().any(|selector| {
                            selector == &target.workspace_id || selector == &target.name
                        })
                    })
                    .cloned()
                    .collect(),
                _ => self.targets.clone(),
            })
        }

        fn open(
            &self,
            target: &FederatedWorkspaceTarget,
        ) -> Result<orbit_runtime::Stored, OrbitError> {
            let index = self
                .targets
                .iter()
                .position(|known| known.workspace_id == target.workspace_id)
                .unwrap();
            Ok(self.runtimes[index].stored().clone())
        }
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime_a = runtime_at(root.path());
    let global_b = root.path().join("home-b/.orbit");
    let orbit_b = root.path().join("repo-b/.orbit");
    std::fs::create_dir_all(&global_b).unwrap();
    std::fs::create_dir_all(&orbit_b).unwrap();
    std::fs::write(orbit_b.join("config.toml"), CONFIG).unwrap();
    let runtime_b = orbit_core::composition::from_roots(&global_b, &orbit_b).unwrap();
    let ws_a = runtime_a.base().workspace_id().unwrap();
    let ws_b = runtime_b.base().workspace_id().unwrap();
    assert_ne!(ws_a, ws_b);

    let catalog = Arc::new(TwoWorkspaces {
        targets: vec![
            FederatedWorkspaceTarget {
                workspace_id: ws_a.clone(),
                name: runtime_a.base().workspace_label(),
                repo_root: root.path().join("repo"),
            },
            FederatedWorkspaceTarget {
                workspace_id: ws_b.clone(),
                name: "repo-b".into(),
                repo_root: root.path().join("repo-b"),
            },
        ],
        runtimes: vec![runtime_a.clone(), runtime_b],
    });
    let runtime = orbit_core::runtime::with_workspace_catalog(runtime_a, catalog);

    let id = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Order-insensitive grant reuse".into(),
            tags: vec!["resident".into()],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let body = json!({
        "schema": "resident.mandate/v1",
        "goal": "Cover both workspaces",
        "exit_criteria": ["Done"],
        "deadline": "2030-01-01T00:00:00Z",
        "workspaces": [ws_a, ws_b],
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        &runtime,
        &id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                body.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();

    let first = call(
        &runtime,
        "orbit.resident.grant",
        json!({
            "task_id": id, "add": ["dispatch"],
            "workspaces": [ws_a, ws_b],
            "quote": QUOTE, "model": "claude"
        }),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(first["outcome"], "requested");
    assert!(first.get("deduplicated").is_none());
    let request_id = first["request"]["id"].as_str().unwrap().to_string();

    let second = call(
        &runtime,
        "orbit.resident.grant",
        json!({
            "task_id": id, "add": ["dispatch"],
            "workspaces": [ws_b, ws_a],
            "quote": QUOTE, "model": "claude"
        }),
        &orchestrator(),
    )
    .unwrap();
    assert_eq!(second["outcome"], "requested");
    assert_eq!(second["deduplicated"], true);
    assert_eq!(second["request"]["id"].as_str().unwrap(), request_id);
    assert_eq!(
        show(&runtime, &id)["open_requests"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    task::answer_decision_request_as_human(
        &runtime,
        &request_id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap();
    let effective = &show(&runtime, &id)["effective_authority"];
    assert_eq!(effective["rights"], json!(["dispatch"]));
    assert_eq!(effective["workspaces"], json!([ws_a, ws_b]));
}

pub(super) fn grant_answer_keeps_workspace_refusal_expected_and_propagates_io_error() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    let (id, ws_id) = mandate(&runtime, "2030-01-01T00:00:00Z");

    let raised = call(
        &runtime,
        "orbit.resident.grant",
        json!({
            "task_id": id,
            "add": ["dispatch"],
            "workspaces": [ws_id],
            "quote": QUOTE,
            "model": "claude"
        }),
        &orchestrator(),
    )
    .unwrap();
    let request_id = raised["request"]["id"].as_str().unwrap().to_string();

    // 1. Precondition refusal: narrow the mandate's workspace list so the
    //    requested workspace is no longer covered while authority revision
    //    stays unchanged. Answering `grant` returns `AnswerNotApplicable`
    //    (classified `Expected`), applies nothing, and keeps the request open.
    let narrowed_mandate = json!({
        "schema": "resident.mandate/v1",
        "goal": "Deliver the remaining scribe v2 slices",
        "exit_criteria": ["Every scribe-v2 task is done or rejected"],
        "deadline": "2030-01-01T00:00:00Z",
        "workspaces": ["ws_other"],
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        &runtime,
        &id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                narrowed_mandate.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    let refused_err = task::answer_decision_request_as_human(
        &runtime,
        &request_id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap_err();
    assert!(
        matches!(
            refused_err,
            OrbitError::DecisionRefused {
                code: DecisionRefusalCode::AnswerNotApplicable,
                ..
            }
        ),
        "expected AnswerNotApplicable for out-of-mandate workspace, got: {refused_err:?}"
    );
    assert_eq!(
        classify_failure(
            "decision answer",
            AuditEventStatus::Failure,
            Some(&refused_err.to_string()),
        ),
        FailureClass::Expected,
        "{refused_err}"
    );
    assert_eq!(show(&runtime, &id)["authority"]["revision"], 0);
    assert_eq!(
        task::get_decision_request(&runtime, &request_id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Open
    );

    // 2. Runtime I/O error: restore the mandate, then replace `.orbit/config.yaml`
    //    with a directory so `rt.base().workspace_id()` inside
    //    `ensure_grantable_workspaces` fails with `OrbitError::Io`. The I/O error
    //    must propagate unchanged (not wrapped as `AnswerNotApplicable`) and
    //    classify as `Unexpected`.
    let restored_mandate = json!({
        "schema": "resident.mandate/v1",
        "goal": "Deliver the remaining scribe v2 slices",
        "exit_criteria": ["Every scribe-v2 task is done or rejected"],
        "deadline": "2030-01-01T00:00:00Z",
        "workspaces": [ws_id],
        "crew": "sol",
        "cadence": {"floor_minutes": 10, "heartbeat_minutes": 120}
    });
    task::update_task_as_human(
        &runtime,
        &id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(
                "resident/mandate.json",
                restored_mandate.to_string(),
            )],
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    let config_yaml = root.path().join("repo/.orbit/config.yaml");
    let saved_config = std::fs::read(&config_yaml).unwrap();
    std::fs::remove_file(&config_yaml).unwrap();
    std::fs::create_dir(&config_yaml).unwrap();
    let io_err = task::answer_decision_request_as_human(
        &runtime,
        &request_id,
        "grant",
        None,
        "human:daniel".into(),
        Some("cli".into()),
    )
    .unwrap_err();
    std::fs::remove_dir(&config_yaml).unwrap();
    std::fs::write(&config_yaml, saved_config).unwrap();
    assert!(
        matches!(io_err, OrbitError::Io(_)),
        "expected OrbitError::Io to propagate unchanged, got: {io_err:?}"
    );
    assert_eq!(
        classify_failure(
            "decision answer",
            AuditEventStatus::Failure,
            Some(&io_err.to_string()),
        ),
        FailureClass::Unexpected,
        "{io_err}"
    );
    assert_eq!(show(&runtime, &id)["authority"]["revision"], 0);
    assert_eq!(
        task::get_decision_request(&runtime, &request_id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Open
    );
}

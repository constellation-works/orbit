//! Artifact diagnostics and the reviewer's list-before-read procedure, through
//! the public tool boundary. Mutable fixtures run in isolated child processes.

use orbit_common::{NotFoundKind, OrbitError};
use orbit_core::app::task;
use orbit_core::app::task::TaskStartRequest;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::OrbitRuntime;
use orbit_engine::ReviewGate;
use orbit_engine::ReviewLandingRequest;
use orbit_types::task::TaskStatus;
use orbit_types::task::{
    ArtifactManifestV2, ArtifactWriter, MAX_TASK_ARTIFACT_CONTENT_BYTES,
    TASK_ARTIFACT_MANIFEST_FILE_NAME, TASK_ARTIFACTS_DIR_NAME, TaskArtifact,
};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::{
    REVIEW_BASELINE_ARTIFACT, REVIEW_EVIDENCE_HOLD_ARTIFACT, REVIEW_GATE_ARTIFACT,
    REVIEW_MANIFEST_ARTIFACT, REVIEW_REPORT_ARTIFACT, REVIEW_REPORT_HISTORY_ARTIFACT,
    ReviewCertificate,
};
use serde_json::json;

use super::review_gate_audit::Fixture;

fn task_starts_admit_artifacts_before_any_persistence() {
    let fixture = Fixture::new();
    for status in [TaskStatus::Proposed, TaskStatus::Backlog] {
        let task = task::add_task(
            fixture.runtime.run(),
            TaskAddParams {
                title: "Start artifact admission".into(),
                description: "Reject forged review records before starting.".into(),
                acceptance_criteria: vec!["Only admitted artifacts persist.".into()],
                plan: "Check artifact admission.".into(),
                status: Some(status),
                ..Default::default()
            },
        )
        .unwrap();
        let comments = task::get_task_comments(fixture.runtime.stored(), &task.id).unwrap();
        let history = task::get_task_history(fixture.runtime.stored(), &task.id).unwrap();
        let start = |path: &str, content: &str| {
            // The tool schema currently rejects artifact fields. Exercise the
            // shared runtime writer its start handler calls, so admission here
            // cannot be satisfied by that transport-only rejection.
            task::start_task_with_identity_and_crew(
                fixture.runtime.run(),
                &task.id,
                TaskStartRequest {
                    note: None,
                    comment: Some("Admitted artifacts".into()),
                    agent: None,
                    model: Some("codex".into()),
                    crew_override: None,
                    plan: None,
                    field_edits: TaskUpdateParams {
                        description: Some("Admitted start".into()),
                        upsert_artifacts: vec![
                            TaskArtifact::from_text("ordinary.txt", "ordinary evidence"),
                            TaskArtifact::from_text(path, content),
                        ],
                        ..Default::default()
                    },
                    artifact_owner: None,
                },
            )
        };
        for reserved in [
            REVIEW_GATE_ARTIFACT,
            REVIEW_EVIDENCE_HOLD_ARTIFACT,
            REVIEW_MANIFEST_ARTIFACT,
            REVIEW_BASELINE_ARTIFACT,
            REVIEW_REPORT_HISTORY_ARTIFACT,
            "review-future.json",
        ] {
            for path in [
                reserved.to_string(),
                format!(" ./ ./{reserved}\t"),
                reserved.to_ascii_uppercase(),
            ] {
                let result = start(&path, "{}");
                assert!(
                    matches!(result, Err(OrbitError::InvalidInput(_))),
                    "a start must not grant review certificate authority: {path}: {result:?}"
                );
            }
        }
        for report in [
            json!({}),
            json!({"schema_version": 99, "attempt_id": "attempt", "verdict": "accept"}),
            json!({"schema_version": 1, "attempt_id": " ", "verdict": "accept"}),
        ] {
            let result = start(" ./ review-report.json\t", &report.to_string());
            assert!(matches!(result, Err(OrbitError::InvalidInput(_))));
        }
        assert_eq!(
            task::get_task(fixture.runtime.stored(), &task.id).unwrap(),
            task
        );
        assert_eq!(
            task::get_task_comments(fixture.runtime.stored(), &task.id).unwrap(),
            comments
        );
        assert_eq!(
            task::get_task_history(fixture.runtime.stored(), &task.id).unwrap(),
            history
        );
        assert!(
            task::get_task_artifact_manifest(fixture.runtime.stored(), &task.id)
                .unwrap()
                .is_empty(),
            "a rejected start must persist neither the forged record nor ordinary batch members"
        );

        let report = json!({"schema_version": 1, "attempt_id": "attempt", "verdict": "incomplete"});
        start(" ./ review-report.json\t", &report.to_string())
            .expect("ordinary evidence and schema-valid reviewer reports remain accepted on start");
        assert_eq!(
            task::get_task(fixture.runtime.stored(), &task.id)
                .unwrap()
                .status,
            TaskStatus::InProgress
        );
        for (path, content) in [
            ("ordinary.txt", "ordinary evidence".to_string()),
            (REVIEW_REPORT_ARTIFACT, report.to_string()),
        ] {
            assert_eq!(
                task::get_task_artifact(fixture.runtime.stored(), &task.id, path)
                    .unwrap()
                    .unwrap()
                    .content,
                content.as_bytes()
            );
        }
    }
}

fn local_artifact_writers_cannot_forge_or_pin_review_certificates() {
    let mut fixture = Fixture::new();
    let source = fixture.repo.join(".orbit/tmp/forged.json");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, "{}").unwrap();
    let before = task::get_task(fixture.runtime.stored(), &fixture.task_id).unwrap();
    let comments = task::get_task_comments(fixture.runtime.stored(), &fixture.task_id).unwrap();
    let history = task::get_task_history(fixture.runtime.stored(), &fixture.task_id).unwrap();
    for reserved in [
        REVIEW_GATE_ARTIFACT,
        REVIEW_EVIDENCE_HOLD_ARTIFACT,
        REVIEW_MANIFEST_ARTIFACT,
        REVIEW_BASELINE_ARTIFACT,
        REVIEW_REPORT_HISTORY_ARTIFACT,
        "review-future.json",
    ] {
        for path in [
            reserved.to_string(),
            format!("./{reserved}"),
            format!(" {reserved}"),
            format!(" ./ ./{reserved}\t"),
            reserved.to_ascii_uppercase(),
        ] {
            let put = orbit_core::adapter::tool_execution::run_tool(
                fixture.runtime.run(),
                "orbit.task.artifact.put",
                json!({"id": fixture.task_id, "model": "codex", "path": path, "source_path": source}),
            );
            let update = task::update_task_with_identity(
                fixture.runtime.run(),
                &fixture.task_id,
                TaskUpdateParams {
                    description: Some("Forged document".into()),
                    comment: Some("Forged comment".into()),
                    upsert_artifacts: vec![
                        TaskArtifact::from_text("ordinary.txt", "must not persist"),
                        TaskArtifact::from_text(&path, "{}"),
                    ],
                    ..Default::default()
                },
                None,
                Some("codex".into()),
            );
            for result in [put.map(|_| ()), update.map(|_| ())] {
                assert!(
                    matches!(result, Err(OrbitError::InvalidInput(_))),
                    "{path}: {result:?}"
                );
            }
        }
    }
    // The attributed runtime entry point backs the CLI and dashboard too;
    // a human label cannot grant the deterministic system writer's authority.
    task::update_task_as_human(
        fixture.runtime.run(),
        &fixture.task_id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(REVIEW_GATE_ARTIFACT, "{}")],
            ..Default::default()
        },
        "system".into(),
    )
    .expect_err("an actor label must not grant certificate authority");
    assert_eq!(
        task::get_task(fixture.runtime.stored(), &fixture.task_id).unwrap(),
        before
    );
    assert_eq!(
        task::get_task_comments(fixture.runtime.stored(), &fixture.task_id).unwrap(),
        comments
    );
    assert_eq!(
        task::get_task_history(fixture.runtime.stored(), &fixture.task_id).unwrap(),
        history
    );
    assert!(
        task::get_task_artifact_manifest(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .is_empty()
    );

    fixture.admit();
    fixture.put_report(&json!({
        "schema_version": 1, "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "accept", "summary": "Checked candidate.",
        "validation": [{"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"}],
    }));
    fixture
        .settle()
        .expect("system settlement must issue its certificate");
    let stored = task::get_task_artifact(
        fixture.runtime.stored(),
        &fixture.task_id,
        REVIEW_GATE_ARTIFACT,
    )
    .unwrap()
    .unwrap();
    let certificate: ReviewCertificate = serde_json::from_slice(&stored.content).unwrap();
    assert!(certificate.verdict.passed());
    let metadata =
        task::get_task_artifact_manifest(fixture.runtime.stored(), &fixture.task_id).unwrap();
    assert_eq!(
        metadata
            .iter()
            .find(|file| file.path == REVIEW_GATE_ARTIFACT)
            .unwrap()
            .writer,
        Some(ArtifactWriter::System)
    );

    let mut forged = certificate.clone();
    forged.attempt_id = "forged-future-attempt".into();
    forged.issued_at += chrono::Duration::days(36500);
    std::fs::write(&source, serde_json::to_vec(&forged).unwrap()).unwrap();
    orbit_core::adapter::tool_execution::run_tool(fixture.runtime.run(),
        "orbit.task.artifact.put",
        json!({"id": fixture.task_id, "model": "codex", "path": REVIEW_GATE_ARTIFACT, "source_path": source}),
    ).expect_err("a future-dated agent certificate must not pin the gate");
    assert_eq!(
        task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_GATE_ARTIFACT
        )
        .unwrap()
        .unwrap()
        .content,
        stored.content
    );

    orbit_core::test_support::EngineHost::new(fixture.runtime.run())
        .record_review_landing(&ReviewLandingRequest {
            run_id: fixture.input["job_run_id"].as_str().unwrap().into(),
            task_ids: vec![fixture.task_id.clone()],
            workspace_path: fixture.repo.clone(),
            pr_number: "1".into(),
            base: "main".into(),
            reviewed_head_sha: certificate.final_candidate.commit.clone(),
            managed_merge: true,
            landed_commit: Some(certificate.final_candidate.commit.clone()),
        })
        .unwrap();
    let landings = fixture
        .runtime
        .sqlite_store()
        .unwrap()
        .read()
        .and_then(|snapshot| snapshot.review().landings(&certificate.attempt_id))
        .unwrap();
    assert_eq!(
        landings.len(),
        1,
        "landing must read the settlement certificate"
    );
    assert!(landings[0].covered, "{landings:?}");
}

fn reserved_review_prefix_is_refused_before_attachment_and_nonreserved_evidence_succeeds() {
    let fixture = Fixture::new();
    let source = fixture.repo.join(".orbit/tmp/checks.json");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, br#"{"checks":[]}"#).unwrap();

    for path in [
        "Review-Checks.json",
        "REVIEW-EVIDENCE.json",
        "review-future.json",
    ] {
        let error = orbit_core::adapter::tool_execution::run_tool(
            fixture.runtime.run(),
            "orbit.task.artifact.put",
            json!({"id": fixture.task_id, "model": "codex", "path": path, "source_path": source}),
        )
        .expect_err("ordinary evidence in the reserved review namespace must be refused");
        assert!(
            matches!(error, OrbitError::InvalidInput(_)),
            "the refusal must protect the review gate's system-writer boundary: {path}: {error:?}"
        );
        assert!(
            error.to_string().contains("review-"),
            "the refusal must name the reserved `review-` prefix that protects the review gate's system writer: {path}: {error}"
        );
        assert!(
            error.to_string().contains("examination-checks.json"),
            "the refusal must name a nonreserved rename recovery that protects the review gate's system writer: {path}: {error}"
        );
    }
    assert!(
        task::get_task_artifact_manifest(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .is_empty(),
        "a refused reserved upload must not attach any artifact"
    );

    let put = orbit_core::adapter::tool_execution::run_tool(
        fixture.runtime.run(),
        "orbit.task.artifact.put",
        json!({
            "id": fixture.task_id,
            "model": "codex",
            "path": "./examination-checks.json",
            "source_path": source,
        }),
    )
    .expect("ordinary evidence under a nonreserved name must be accepted");
    assert_eq!(
        put["stored_artifacts"],
        json!([{
            "path": "examination-checks.json",
            "size": br#"{"checks":[]}"#.len(),
            "media_type": "application/json",
        }]),
        "one put must name the artifact as stored: canonical path, size and media type"
    );
    let stored = task::get_task_artifact(
        fixture.runtime.stored(),
        &fixture.task_id,
        "examination-checks.json",
    )
    .unwrap()
    .expect("the renamed ordinary evidence must be stored");
    assert_eq!(stored.content, br#"{"checks":[]}"#);
}

fn artifact_put_receipt_survives_same_path_replacement_before_projection() {
    let fixture = Fixture::new();
    let scratch = fixture.repo.join(".orbit/tmp");
    std::fs::create_dir_all(&scratch).unwrap();
    let first_source = scratch.join("first.json");
    std::fs::write(&first_source, "first").unwrap();

    let replacement_runtime = fixture.runtime.clone();
    let replacement_task_id = fixture.task_id.clone();
    let response = orbit_core::test_support::with_artifact_put_after_write_hook(
        move || {
            orbit_core::app::task::update_task_with_identity(
                replacement_runtime.run(),
                &replacement_task_id,
                TaskUpdateParams {
                    upsert_artifacts: vec![TaskArtifact {
                        path: "payload.json".into(),
                        content: b"replacement".to_vec(),
                        media_type: "application/x-second".into(),
                        created_by: None,
                    }],
                    ..Default::default()
                },
                None,
                Some("codex".into()),
            )
            .expect("commit same-path replacement before projecting first response");
        },
        || {
            orbit_core::adapter::tool_execution::run_tool(
                fixture.runtime.run(),
                "orbit.task.artifact.put",
                json!({
                    "id": fixture.task_id,
                    "model": "codex",
                    "path": "./payload.json",
                    "source_path": first_source,
                }),
            )
            .expect("first put returns its committed-write receipt")
        },
    );

    assert_eq!(
        response["stored_artifacts"],
        json!([{
            "path": "payload.json",
            "size": 5,
            "media_type": "application/json",
        }]),
    );
    let manifest =
        task::get_task_artifact_manifest(fixture.runtime.stored(), &fixture.task_id).unwrap();
    assert_eq!(manifest.len(), 1);
    assert_eq!(manifest[0].path, "payload.json");
    assert_eq!(manifest[0].size_bytes, 11);
    assert_eq!(manifest[0].media_type, "application/x-second");
    assert_eq!(
        task::get_task_artifact(fixture.runtime.stored(), &fixture.task_id, "payload.json")
            .unwrap()
            .unwrap()
            .content,
        b"replacement",
    );
}

fn full_review_inventory_is_accepted_through_the_agent_artifact_tool() {
    let fixture = Fixture::new();
    let source = fixture.repo.join(".orbit/tmp/full-review-areas.json");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    let content = br#"{"schema_version":1,"areas":[],"exclusions":[]}"#;
    std::fs::write(&source, content).unwrap();

    orbit_core::adapter::tool_execution::run_tool(
        fixture.runtime.run(),
        "orbit.task.artifact.put",
        json!({
            "id": fixture.task_id,
            "model": "codex",
            "source_path": source,
            "path": "full-review-areas.json"
        }),
    )
    .expect("the coordinator inventory name must be accepted from an agent caller");

    let stored = task::get_task_artifact(
        fixture.runtime.stored(),
        &fixture.task_id,
        "full-review-areas.json",
    )
    .unwrap()
    .expect("the coordinator inventory must be stored");
    assert_eq!(stored.content, content);
}

fn normalized_reviewer_reports_are_validated_on_put_and_update() {
    let mut fixture = Fixture::new();
    fixture.admit();
    let source = fixture.repo.join(".orbit/tmp/report.json");
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    let path = " ./ review-report.json\t";
    for report in [
        json!({}),
        json!({"schema_version": 99, "attempt_id": "attempt", "verdict": "accept"}),
        json!({"schema_version": 1, "attempt_id": " ", "verdict": "accept"}),
    ] {
        std::fs::write(&source, report.to_string()).unwrap();
        let put = orbit_core::adapter::tool_execution::run_tool(
            fixture.runtime.run(),
            "orbit.task.artifact.put",
            json!({"id": fixture.task_id, "model": "codex", "path": path, "source_path": source}),
        );
        let update = task::update_task_with_identity(
            fixture.runtime.run(),
            &fixture.task_id,
            TaskUpdateParams {
                upsert_artifacts: vec![TaskArtifact::from_text(path, report.to_string())],
                ..Default::default()
            },
            None,
            Some("codex".into()),
        );
        for result in [put.map(|_| ()), update.map(|_| ())] {
            assert!(matches!(result, Err(OrbitError::InvalidInput(_))));
        }
    }
    assert!(
        task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_REPORT_ARTIFACT
        )
        .unwrap()
        .is_none()
    );
    let report = json!({"schema_version": 1, "attempt_id": fixture.input["admission"]["attempt_id"], "verdict": "incomplete"});
    task::update_task_with_identity(
        fixture.runtime.run(),
        &fixture.task_id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact::from_text(path, report.to_string())],
            ..Default::default()
        },
        None,
        Some("codex".into()),
    )
    .expect("the validated reviewer report exception still accepts normalized paths");
    assert!(
        task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_REPORT_ARTIFACT
        )
        .unwrap()
        .is_some()
    );
    assert!(
        task::get_task_artifact(
            fixture.runtime.stored(),
            &fixture.task_id,
            REVIEW_REPORT_HISTORY_ARTIFACT
        )
        .unwrap()
        .is_some()
    );
}

fn artifact_errors_explain_the_source_file_listing_and_size_remedies() {
    let fixture = Fixture::new();
    let scratch = fixture.repo.join(".orbit/tmp");
    std::fs::create_dir_all(&scratch).unwrap();
    let source = scratch.join("evidence.txt");
    std::fs::write(&source, "bounded evidence").unwrap();

    for field in ["content", "file", "file_path", "src", "name"] {
        let mut input = json!({"id": fixture.task_id, "path": "evidence.txt"});
        input[field] = json!("wrong argument");
        let error = orbit_core::adapter::tool_execution::run_tool(
            fixture.runtime.run(),
            "orbit.task.artifact.put",
            input,
        )
        .expect_err("incorrect artifact fields remain rejected");
        let expected = if field == "name" {
            "path"
        } else {
            "source_path"
        };
        assert_eq!(
            error.did_you_mean(),
            Some([expected.to_string()].as_slice()),
            "{field}: {error}"
        );
        assert!(error.to_string().contains(expected), "{field}: {error}");
    }
    let error = orbit_core::adapter::tool_execution::run_tool(
        fixture.runtime.run(),
        "orbit.task.artifact.put",
        json!({"id": fixture.task_id, "path": "evidence.txt"}),
    )
    .expect_err("an artifact name alone cannot supply the bytes");
    for hint in ["source_path", "artifact name", ".orbit/tmp/"] {
        assert!(error.to_string().contains(hint), "{error}");
    }

    for input in [
        json!({"id": fixture.task_id}),
        json!({"id": fixture.task_id, "path": "."}),
    ] {
        let error = orbit_core::adapter::tool_execution::run_tool(
            fixture.runtime.run(),
            "orbit.task.artifact.get",
            input,
        )
        .expect_err("get reads one artifact rather than listing a directory");
        // [ORB-17648] An in-process (CLI-surface) caller gets CLI syntax,
        // never the MCP tool-call spelling.
        for hint in ["orbit task show", "--fields artifacts"] {
            assert!(error.to_string().contains(hint), "{error}");
        }
        assert!(
            !error.to_string().contains("orbit.task.show"),
            "CLI hint must not name the MCP tool: {error}"
        );
    }

    let put = || {
        orbit_core::adapter::tool_execution::run_tool(
            fixture.runtime.run(),
            "orbit.task.artifact.put",
            json!({"id": fixture.task_id, "source_path": source, "path": "evidence.txt"}),
        )
    };
    std::fs::File::create(&source)
        .unwrap()
        .set_len(MAX_TASK_ARTIFACT_CONTENT_BYTES + 1)
        .unwrap();
    let error = put().expect_err("oversized evidence must stay bounded");
    for hint in ["digest", "bounded", "gzipped excerpt"] {
        assert!(error.to_string().contains(hint), "{error}");
    }
    assert!(
        task::get_task_artifact_manifest(fixture.runtime.stored(), &fixture.task_id)
            .unwrap()
            .is_empty(),
        "refused inputs must not attach artifacts"
    );
    std::fs::write(&source, "bounded evidence").unwrap();
    put().expect("a complete source_path call still attaches evidence");
    let read = orbit_core::adapter::tool_execution::run_tool(
        fixture.runtime.run(),
        "orbit.task.artifact.get",
        json!({"id": fixture.task_id, "path": "evidence.txt"}),
    )
    .unwrap();
    assert_eq!(read["content"], "bounded evidence");
}

/// The artifact listing a review preflight reads before any optional `get`.
/// It is a metadata projection, so it never carries artifact content.
fn listed_artifact_paths(runtime: &OrbitRuntime, task_id: &str) -> Vec<String> {
    let (tool, input) = orbit_types::tool::tool_family_call(
        "orbit.task.show",
        json!({"id": task_id, "field": "artifacts"}),
    );
    let listing = orbit_core::adapter::command::execute_tool_command(
        runtime.run(),
        &tool,
        input,
        None,
        Some("codex".into()),
    )
    .unwrap();
    let available = listing.as_array().expect("artifact metadata list");
    assert!(
        available
            .iter()
            .all(|artifact| artifact.get("content").is_none()),
        "the artifacts projection is metadata-only: {listing}"
    );
    available
        .iter()
        .map(|artifact| {
            artifact["path"]
                .as_str()
                .expect("artifact path")
                .to_string()
        })
        .collect()
}

fn review_preflight_fetches_only_existing_optional_artifacts() {
    let mut fixture = Fixture::new();
    fixture.admit();
    let task_id = fixture.task_id.to_string();
    let optional = [
        REVIEW_EVIDENCE_HOLD_ARTIFACT,
        REVIEW_REPORT_ARTIFACT,
        REVIEW_REPORT_HISTORY_ARTIFACT,
    ];
    let listed = listed_artifact_paths(&fixture.runtime, &task_id);
    assert!(
        optional
            .iter()
            .all(|path| !listed.iter().any(|l| l == path)),
        "a fresh review lists no optional artifact, so none is fetched: {listed:?}"
    );
    orbit_core::adapter::tool_execution::run_tool(
        fixture.runtime.run(),
        "orbit.task.artifact.get",
        json!({"id": task_id, "path": REVIEW_MANIFEST_ARTIFACT}),
    )
    .expect("the required manifest is readable");

    fixture.put_report(&json!({
        "schema_version": 1,
        "attempt_id": fixture.input["admission"]["attempt_id"],
        "verdict": "incomplete", "summary": "Retained review progress.",
        "validation": [{"id": "V1", "command": "fixture check", "outcome": "passed", "role": "required"}],
    }));
    let listed = listed_artifact_paths(&fixture.runtime, &task_id);
    for path in [REVIEW_REPORT_ARTIFACT, REVIEW_REPORT_HISTORY_ARTIFACT] {
        assert!(
            listed.iter().any(|l| l == path),
            "{path} is listed after the report is put: {listed:?}"
        );
        orbit_core::adapter::tool_execution::run_tool(
            fixture.runtime.run(),
            "orbit.task.artifact.get",
            json!({"id": task_id, "path": path}),
        )
        .expect("a listed artifact is readable");
    }
    assert!(
        listed
            .iter()
            .all(|path| path != REVIEW_EVIDENCE_HOLD_ARTIFACT),
        "{listed:?}"
    );
}

fn doc_duties_discovery_fetches_only_listed_ledgers() {
    let fixture = Fixture::new();
    let runtime = &fixture.runtime;
    let make_task = |title: &str, ledger: Option<String>| {
        let task = task::add_task(
            runtime.run(),
            TaskAddParams {
                title: title.into(),
                description: "Doc-duties discovery candidate.".into(),
                acceptance_criteria: vec!["Discovery is metadata-first.".into()],
                ..Default::default()
            },
        )
        .unwrap();
        if let Some(ledger) = ledger {
            task::update_task_with_identity(
                runtime.run(),
                &task.id,
                TaskUpdateParams {
                    upsert_artifacts: vec![TaskArtifact::from_text(
                        "doc-duties-ledger.json",
                        ledger,
                    )],
                    ..Default::default()
                },
                None,
                Some("codex".into()),
            )
            .unwrap();
        }
        task.id.to_string()
    };
    let v1 = json!({"schema_version": 1, "documents": [{"path": "docs/a.md", "attempted_on": "2026-01-01", "outcome": "clean"}]}).to_string();
    let v2 = json!({"schema_version": 2, "state": {"docs/a.md": [{"attempted_on": "2026-02-01", "outcome": "clean"}]}, "documents": []}).to_string();
    let oldest = make_task("oldest ledger", Some(v1));
    let middle = make_task("no ledger", None);
    let newest = make_task("newest ledger", Some(v2.clone()));

    // Discovery goes through the metadata-only artifacts projection: only the
    // tasks that hold a ledger list one, and a listed ledger reads back whole.
    let has_ledger = |id: &String| {
        listed_artifact_paths(runtime, id)
            .iter()
            .any(|path| path == "doc-duties-ledger.json")
    };
    assert!(has_ledger(&newest) && has_ledger(&oldest));
    assert!(!has_ledger(&middle), "an unlisted task holds no ledger");
    let read = orbit_core::adapter::tool_execution::run_tool(
        runtime.run(),
        "orbit.task.artifact.get",
        json!({"id": newest, "path": "doc-duties-ledger.json"}),
    )
    .unwrap();
    assert_eq!(read["content"], v2);

    // A direct GET for a well-formed absent artifact stays typed not-found
    // and now explains metadata-only discovery; valid retrieval is unchanged.
    let error = orbit_core::adapter::tool_execution::run_tool(
        runtime.run(),
        "orbit.task.artifact.get",
        json!({"id": middle, "path": "doc-duties-ledger.json"}),
    )
    .expect_err("an absent ledger must stay refused, not fabricated");
    assert!(
        matches!(
            error,
            OrbitError::NotFound {
                kind: NotFoundKind::Artifact,
                ..
            }
        ),
        "{error:?}"
    );
    // [ORB-17648] CLI-surface not-found names the CLI listing command.
    for hint in ["orbit task show", "--fields artifacts"] {
        assert!(error.to_string().contains(hint), "{error}");
    }
    assert!(
        !error.to_string().contains("orbit.task.show"),
        "CLI hint must not name the MCP tool: {error}"
    );
    // The MCP surface keeps its own tool-call spelling for the same refusal.
    let mcp_error =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            runtime.run(),
            "orbit.task.artifact",
            json!({"action": "get", "id": middle, "path": "doc-duties-ledger.json"}),
            None,
            Some("codex".into()),
            orbit_core::adapter::command::ToolEntryPoint::Mcp,
            orbit_types::tool::ToolSessionContext {
                origin_session_id: Some("mcp-session-fixture".into()),
                effective_capabilities: std::collections::BTreeSet::from([
                    orbit_types::tool::McpCapability::Agent,
                ]),
                ..Default::default()
            },
        )
        .expect_err("MCP absent ledger must stay refused, not fabricated");
    for hint in ["orbit_task_show", "field: \"artifacts\""] {
        assert!(mcp_error.to_string().contains(hint), "{mcp_error}");
    }
    let read = orbit_core::adapter::tool_execution::run_tool(
        runtime.run(),
        "orbit.task.artifact.get",
        json!({"id": newest, "path": "doc-duties-ledger.json"}),
    )
    .unwrap();
    assert_eq!(read["content"], v2);
}

fn unknown_task_tools_preserve_audit_classification_and_suppress_disabled_hints() {
    use orbit_core::adapter::command::ToolEntryPoint;
    use orbit_types::telemetry::incident::{FailureClass, classify};
    use orbit_types::tool::{McpCapability, ToolSessionContext};

    let fixture = Fixture::new();
    for entry_point in [ToolEntryPoint::Cli, ToolEntryPoint::Mcp] {
        for name in ["orbit.task.get", "orbit.task.artifact.list"] {
            let error =
                orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
                    fixture.runtime.run(),
                    name,
                    json!({}),
                    None,
                    Some("codex".into()),
                    entry_point,
                    ToolSessionContext {
                        effective_capabilities: std::collections::BTreeSet::from([
                            McpCapability::Agent,
                        ]),
                        ..Default::default()
                    },
                )
                .expect_err("invented names must not become aliases");
            assert!(
                matches!(&error, OrbitError::NotFound { kind: NotFoundKind::Tool, id, .. } if id == name)
            );
            assert!(error.to_string().contains("orbit.task.show"), "{error}");
        }
    }
    for name in ["orbit.task.get", "orbit.task.artifact.list"] {
        let rows = orbit_core::app::audit::list_audit_events(
            fixture.runtime.stored(),
            None,
            Some(name.into()),
            None,
            None,
            100,
        )
        .unwrap();
        assert_eq!(
            rows.len(),
            2,
            "each entry point records exactly one failure"
        );
        for row in rows {
            let (status, classification) = match row.subcommand.as_deref() {
                Some("run") => (AuditEventStatus::Failure, FailureClass::Expected),
                Some("run-mcp") => (AuditEventStatus::Denied, FailureClass::Denied),
                other => panic!("unexpected tool entry point: {other:?}"),
            };
            assert_eq!(row.status, status);
            assert_eq!(classify(&row), classification);
            assert!(row.error_message.as_deref().unwrap().contains(name));
        }
    }
    orbit_core::adapter::command::disable_tool(fixture.runtime.host(), "orbit.task.show").unwrap();
    let error = orbit_core::adapter::command::execute_tool_command(
        fixture.runtime.run(),
        "orbit.task.get",
        json!({}),
        None,
        Some("codex".into()),
    )
    .expect_err("a disabled replacement must not be suggested");
    assert_eq!(
        error.to_string(),
        "tool not found: orbit.task.get; see `orbit tool list` or MCP `tools/list` for valid tool names"
    );
}

crate::scenario_table!(
    unknown_task_tool_suggestions_preserve_audit_and_visibility,
    unknown_task_tools_preserve_audit_classification_and_suppress_disabled_hints
);

crate::scenario_table!(
    artifact_put_receipt_race,
    artifact_put_receipt_survives_same_path_replacement_before_projection
);

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    task_starts_admit_artifacts_before_any_persistence_scenarios,
    task_starts_admit_artifacts_before_any_persistence,
    local_artifact_writers_cannot_forge_or_pin_review_certificates,
    reserved_review_prefix_is_refused_before_attachment_and_nonreserved_evidence_succeeds,
    full_review_inventory_is_accepted_through_the_agent_artifact_tool,
    normalized_reviewer_reports_are_validated_on_put_and_update,
    artifact_errors_explain_the_source_file_listing_and_size_remedies,
    review_preflight_fetches_only_existing_optional_artifacts,
    doc_duties_discovery_fetches_only_listed_ledgers
);

/// Bulk retrieval follows the same root check as singular retrieval.
///
/// The on-disk blob is replaced with a symlink to a byte-identical file
/// outside the artifact directory, which is the case size and sha checks
/// accept. Symlink planting is Unix-only; other hosts do not run the case.
fn bulk_get_task_artifacts_refuses_symlink_outside_artifact_root() {
    #[cfg(unix)]
    refuse_bulk_artifact_symlink();
}

#[cfg(unix)]
fn refuse_bulk_artifact_symlink() {
    let fixture = Fixture::new();
    let runtime = &fixture.runtime;
    let text = b"notes\n".to_vec();
    let binary = b"\0\xffbinary".to_vec();
    let task = task::add_task(
        runtime.run(),
        TaskAddParams {
            title: "Artifact containment".into(),
            description: "Seed artifacts, then point one blob outside the root.".into(),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .expect("seed task");
    task::update_task_with_identity(
        runtime.run(),
        &task.id,
        TaskUpdateParams {
            upsert_artifacts: vec![
                TaskArtifact {
                    path: "notes/readme.txt".into(),
                    media_type: "text/plain".into(),
                    content: text.clone(),
                    created_by: None,
                },
                TaskArtifact {
                    path: "payload.bin".into(),
                    media_type: "application/octet-stream".into(),
                    content: binary.clone(),
                    created_by: None,
                },
            ],
            ..Default::default()
        },
        Some("codex".into()),
        Some(orbit_common::test_fixtures::TEST_CODEX_MODEL.into()),
    )
    .expect("store text and binary artifacts");

    let stored = task::get_task_artifacts(runtime.stored(), &task.id).expect("bulk read");
    let again = task::get_task_artifacts(runtime.stored(), &task.id).expect("stable bulk read");
    assert_eq!(stored, again, "bulk reads keep order, bytes and metadata");
    assert_eq!(
        stored
            .iter()
            .map(|artifact| artifact.path.as_str())
            .collect::<Vec<_>>(),
        ["notes/readme.txt", "payload.bin"]
    );
    assert_eq!(stored[0].content, text);
    assert_eq!(stored[0].media_type, "text/plain");
    assert!(
        stored[0]
            .created_by
            .as_ref()
            .is_some_and(|by| !by.is_empty())
    );
    assert_eq!(stored[1].content, binary);
    assert_eq!(stored[1].media_type, "application/octet-stream");
    for artifact in &stored {
        let one = task::get_task_artifact(runtime.stored(), &task.id, &artifact.path)
            .expect("singular read")
            .expect("artifact present");
        assert_eq!(one, *artifact);
    }

    let blob = find_artifact_blob(&runtime.global_root(), &task.id, "payload.bin");
    assert!(
        blob.components()
            .any(|component| component.as_os_str() == "artifacts"),
        "blob must live under the artifact directory: {}",
        blob.display()
    );
    let artifact_root = std::fs::canonicalize(
        blob.parent()
            .expect("files dir")
            .parent()
            .expect("artifacts dir"),
    )
    .expect("canonicalize artifact root");
    let outside = orbit_core::runtime::data_root(runtime.base())
        .join(format!("outside-twin-{}.bin", task.id));
    std::fs::write(&outside, &binary).expect("write outside twin");
    let outside = std::fs::canonicalize(&outside).expect("canonicalize outside twin");
    assert!(
        !outside.starts_with(&artifact_root),
        "twin must sit outside the artifact directory"
    );
    std::fs::remove_file(&blob).expect("remove artifact blob");
    std::os::unix::fs::symlink(&outside, &blob).expect("plant escaping symlink");

    let bulk = task::get_task_artifacts(runtime.stored(), &task.id)
        .expect_err("bulk read must refuse the escaping blob");
    let singular = task::get_task_artifact(runtime.stored(), &task.id, "payload.bin")
        .expect_err("singular read must refuse the escaping blob");
    assert!(
        matches!(
            &bulk,
            OrbitError::InvalidInput(message) if message.contains("outside the task artifact directory")
        ),
        "bulk containment error: {bulk}"
    );
    assert_eq!(
        bulk.to_string(),
        singular.to_string(),
        "bulk and singular retrieval report the same containment error"
    );
}

#[cfg(unix)]
pub(super) fn find_artifact_blob(
    root: &std::path::Path,
    task_id: &str,
    logical_path: &str,
) -> std::path::PathBuf {
    let workspaces = root.join("tasks/workspaces");
    for workspace in std::fs::read_dir(&workspaces)
        .expect("task workspaces")
        .flatten()
    {
        let artifact_dir = workspace.path().join(task_id).join(TASK_ARTIFACTS_DIR_NAME);
        let manifest_path = artifact_dir.join(TASK_ARTIFACT_MANIFEST_FILE_NAME);
        let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        let manifest: ArtifactManifestV2 =
            serde_yaml::from_str(&raw).expect("parse artifact manifest");
        if let Some(file) = manifest.files.iter().find(|file| file.path == logical_path) {
            return artifact_dir.join(&file.blob);
        }
    }
    panic!("artifact blob for {logical_path} on task {task_id}");
}

/// Remove one logical file from its task's artifact manifest and leave its
/// blob in place. A restore without attachments rebuilds a task this way: the
/// receipt still names the path, and the artifact read finds nothing.
pub(super) fn drop_artifact_manifest_entry(
    root: &std::path::Path,
    task_id: &str,
    logical_path: &str,
) {
    let workspaces = root.join("tasks/workspaces");
    for workspace in std::fs::read_dir(&workspaces)
        .expect("task workspaces")
        .flatten()
    {
        let manifest_path = workspace
            .path()
            .join(task_id)
            .join(TASK_ARTIFACTS_DIR_NAME)
            .join(TASK_ARTIFACT_MANIFEST_FILE_NAME);
        let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        let mut manifest: ArtifactManifestV2 =
            serde_yaml::from_str(&raw).expect("parse artifact manifest");
        let before = manifest.files.len();
        manifest.files.retain(|file| file.path != logical_path);
        assert_eq!(
            manifest.files.len() + 1,
            before,
            "manifest must name {logical_path} on task {task_id}"
        );
        std::fs::write(
            &manifest_path,
            serde_yaml::to_string(&manifest).expect("serialize artifact manifest"),
        )
        .expect("write artifact manifest");
        return;
    }
    panic!("artifact manifest for {logical_path} on task {task_id}");
}

crate::scenario_table!(
    bulk_artifact_containment,
    bulk_get_task_artifacts_refuses_symlink_outside_artifact_root
);

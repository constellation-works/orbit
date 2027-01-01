/// End-to-end coverage for the artifact read surface: attach through the
/// canonical put tool, list compact metadata, then retrieve the payload.
mod artifact_get {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
    use orbit_core::runtime::Run;
    use orbit_types::task::TaskStatus;
    use serde_json::{Value, json};

    use crate::admission_audit::tool_support::{create_task, run_tool_as_operator, test_runtime};

    fn attach(runtime: &Run, task_id: &str, path: &str, content: Vec<u8>) {
        let source = runtime.base().paths().repo_root.join(format!(
            "orbit-artifact-fixture-{}-{}",
            std::process::id(),
            path.replace('/', "_"),
        ));
        std::fs::write(&source, &content).expect("write artifact fixture");
        run_tool_as_operator(
            runtime,
            "orbit.task.artifact.put",
            json!({
                "id": task_id,
                "source_path": source.to_string_lossy(),
                "path": path,
                "model": "codex",
            }),
        )
        .expect("attach artifact");
        std::fs::remove_file(&source).ok();
    }

    fn get(runtime: &Run, task_id: &str, path: &str) -> Value {
        run_tool_as_operator(
            runtime,
            "orbit.task.artifact.get",
            json!({"id": task_id, "path": path}),
        )
        .expect("read artifact")
    }

    fn seeded_task(runtime: &Run, repo_root: &std::path::Path) -> String {
        create_task(
            runtime,
            repo_root,
            "artifact fixture",
            "holds synthetic artifacts",
            TaskStatus::InProgress,
            &[],
        )
        .id
        .to_string()
    }

    #[test]
    fn svg_stays_a_download_and_is_never_classified_as_a_viewable_image() {
        if !crate::admission_audit::isolate(
            module_path!(),
            "svg_stays_a_download_and_is_never_classified_as_a_viewable_image",
        ) {
            return;
        }

        let (_root, runtime, repo_root) = test_runtime();
        let id = seeded_task(&runtime, &repo_root);
        let svg = b"<svg xmlns=\"http://www.w3.org/2000/svg\"><script>alert(1)</script></svg>";
        attach(&runtime, &id, "diagrams/active.svg", svg.to_vec());

        let read = get(&runtime, &id, "diagrams/active.svg");
        assert_eq!(read["media_type"], "image/svg+xml");
        assert_eq!(
            read["presentation"], "opaque",
            "SVG carries active content and must never be handed to a renderer"
        );
        // Still fully retrievable — fail-closed is about rendering, not access.
        let decoded = BASE64_STANDARD
            .decode(read["content_base64"].as_str().expect("base64 payload"))
            .expect("payload decodes");
        assert_eq!(decoded, svg.to_vec());
    }

    #[test]
    fn write_target_fields_are_refused_and_the_plain_read_still_succeeds() {
        if !crate::admission_audit::isolate(
            module_path!(),
            "write_target_fields_are_refused_and_the_plain_read_still_succeeds",
        ) {
            return;
        }

        let (_root, runtime, repo_root) = test_runtime();
        let id = seeded_task(&runtime, &repo_root);
        attach(&runtime, &id, "shots/screen.txt", b"screen".to_vec());

        for field in ["dest_path", "output_path"] {
            let mut input = json!({"id": id, "path": "shots/screen.txt"});
            input[field] = json!(".orbit/tmp/screen.txt");
            let error = run_tool_as_operator(&runtime, "orbit.task.artifact.get", input)
                .expect_err("a write-target field is refused");
            let message = error.to_string();
            assert!(
                message.contains(&format!("unknown field '{field}'"))
                    && message.contains("--out <file>"),
                "{field} must name the CLI file route, got {message}"
            );
        }

        let read = get(&runtime, &id, "shots/screen.txt");
        assert_eq!(read["content"], "screen");
    }

    #[test]
    fn traversal_and_absolute_paths_are_refused_before_any_read() {
        if !crate::admission_audit::isolate(
            module_path!(),
            "traversal_and_absolute_paths_are_refused_before_any_read",
        ) {
            return;
        }

        let (_root, runtime, repo_root) = test_runtime();
        let id = seeded_task(&runtime, &repo_root);

        for path in [
            "../../etc/passwd",
            "/etc/passwd",
            "notes/../../escape.txt",
            "./notes.txt",
            r"notes\escape.txt",
        ] {
            let error = run_tool_as_operator(
                &runtime,
                "orbit.task.artifact.get",
                json!({"id": id, "path": path}),
            )
            .expect_err("traversal must be refused");
            assert!(
                matches!(error, orbit_common::OrbitError::InvalidInput(_)),
                "{path} should be rejected as invalid input, got {error}"
            );
        }
    }
}

use orbit_core::app::task;
use orbit_engine::HostEnvironment;
use orbit_engine::RunLifecycle;
use orbit_types::task::TaskStatus;
use orbit_types::tool::ToolSessionContext;
use serde_json::json;

use crate::admission_audit::tool_support::{create_task, test_runtime};

fn task_artifacts_retain_trusted_local_provenance_and_reject_ssh_mcp_attribution() {
    use orbit_tools::ToolContext;
    use orbit_types::tool::{McpCapability, McpTransport};
    use std::collections::BTreeSet;

    let (_root, runtime, repo_root) = test_runtime();
    let runtime = orbit_core::runtime::with_automation_machine_identity(
        runtime,
        Some("local-runtime-box".into()),
    );
    let task = create_task(
        &runtime,
        &repo_root,
        "artifact provenance task",
        "verifies trusted provenance retention",
        TaskStatus::InProgress,
        &[],
    );

    // 1. Local session with process identity records local process provenance.
    let local_source = repo_root.join("local-proc.txt");
    std::fs::write(&local_source, "from local process").expect("write local fixture");
    let local_process_session = ToolSessionContext {
        effective_capabilities: BTreeSet::from([McpCapability::Operator]),
        process_machine_id: Some("worker-proc-1".into()),
        process_machine_name: Some("worker-host-1".into()),
        caller_machine_id: Some("untrusted-caller-box".into()),
        caller_machine_name: Some("untrusted-caller-host".into()),
        ..Default::default()
    };
    orbit_core::test_support::EngineHost::new(&runtime)
        .run_tool_with_context(
            "orbit.task.artifact.put",
            json!({
                "id": task.id,
                "source_path": local_source.to_string_lossy(),
                "path": "reports/local-proc.txt",
            }),
            ToolContext {
                session_context: local_process_session,
                cwd: Some(repo_root.to_string_lossy().to_string()),
                ..ToolContext::default()
            },
        )
        .expect("local process artifact put");

    // 2. Local session without process identity falls back to trusted runtime identity.
    let runtime_source = repo_root.join("local-runtime.txt");
    std::fs::write(&runtime_source, "from local runtime").expect("write runtime fixture");
    let local_runtime_session = ToolSessionContext {
        effective_capabilities: BTreeSet::from([McpCapability::Operator]),
        process_machine_id: None,
        process_machine_name: Some("worker-host-1".into()),
        caller_machine_id: Some("untrusted-caller-box".into()),
        ..Default::default()
    };
    orbit_core::test_support::EngineHost::new(&runtime)
        .run_tool_with_context(
            "orbit.task.artifact.put",
            json!({
                "id": task.id,
                "source_path": runtime_source.to_string_lossy(),
                "path": "reports/local-runtime.txt",
            }),
            ToolContext {
                session_context: local_runtime_session,
                cwd: Some(repo_root.to_string_lossy().to_string()),
                ..ToolContext::default()
            },
        )
        .expect("local runtime artifact put");

    // 3. SSH MCP session carries self-asserted caller labels and destination process id;
    // preloaded payload is accepted, but origin remains None.
    let ssh_session = ToolSessionContext {
        effective_capabilities: BTreeSet::from([McpCapability::Operator]),
        transport: Some(McpTransport::SshMcp),
        process_machine_id: Some("destination-machine".into()),
        process_machine_name: Some("destination-host".into()),
        caller_machine_id: Some("remote-spoke-box".into()),
        caller_machine_name: Some("remote-spoke-host".into()),
        ..Default::default()
    };
    orbit_core::test_support::EngineHost::new(&runtime)
        .run_tool_with_context(
            "orbit.task.artifact.put",
            json!({
                "id": task.id,
                "artifacts": [{
                    "path": "reports/ssh-remote.txt",
                    "media_type": "text/plain",
                    "content": "from ssh remote",
                }],
            }),
            ToolContext {
                session_context: ssh_session,
                cwd: Some(repo_root.to_string_lossy().to_string()),
                ..ToolContext::default()
            },
        )
        .expect("ssh mcp artifact put");

    let manifest =
        task::get_task_artifact_manifest(runtime.stored(), &task.id).expect("artifact manifest");

    let proc_art = manifest
        .iter()
        .find(|a| a.path == "reports/local-proc.txt")
        .expect("local proc artifact");
    assert_eq!(
        proc_art.origin,
        Some(orbit_types::task::ExecutionLocation {
            machine_id: "worker-proc-1".into(),
            machine_name: Some("worker-host-1".into()),
        })
    );

    let runtime_art = manifest
        .iter()
        .find(|a| a.path == "reports/local-runtime.txt")
        .expect("local runtime artifact");
    assert_eq!(
        runtime_art.origin,
        Some(orbit_types::task::ExecutionLocation {
            machine_id: "local-runtime-box".into(),
            machine_name: Some("worker-host-1".into()),
        })
    );

    let remote_art = manifest
        .iter()
        .find(|a| a.path == "reports/ssh-remote.txt")
        .expect("remote artifact");
    assert_eq!(remote_art.origin, None);
}

/// Coverage evidence is read only after its action stops, when nobody can fix
/// it, so malformed coverage must name the field, type and template recovery
/// at put and store nothing; well-formed evidence bytes remain unchanged.
fn artifact_put_refuses_malformed_coverage_evidence_with_the_parse_error() {
    use crate::admission_audit::tool_support::run_tool_as_operator;

    let (_root, runtime, repo_root) = test_runtime();
    let task = create_task(
        &runtime,
        &repo_root,
        "coverage evidence task",
        "receives automation coverage evidence",
        TaskStatus::InProgress,
        &[],
    );
    let put = |content: &str| {
        let source = repo_root.join("automation-coverage-fixture.json");
        std::fs::write(&source, content).expect("write coverage fixture");
        let result = run_tool_as_operator(
            &runtime,
            "orbit.task.artifact.put",
            json!({
                "id": task.id,
                "source_path": source.to_string_lossy(),
                "path": "automation-coverage.json",
                "model": "codex",
            }),
        );
        std::fs::remove_file(&source).ok();
        result
    };

    let revision = json!({"commit": "c1", "tree": "t1"});
    let evidence = json!({
        "schema_version": 2,
        "batch_id": "batch",
        "consumer": "consumer",
        "epoch": "epoch",
        "input_digest": "digest",
        "action_id": task.id,
        "attempt": 1,
        "coverage": "landed_code_review_v1",
        "from_exclusive": revision,
        "through_inclusive": revision,
        "examined_commits": ["c1"],
        "examined_deliveries": ["pr:owner/repo:1"],
        "examination_complete": true,
        "delivery_examinations": [{
            "delivery": "pr:owner/repo:1",
            "examined_paths": ["src/lib.rs"],
            "skipped_paths": [],
            "verdict": {"findings": ["finding-id"]},
            "rationale": "Reviewed the complete changed path and filed the observed defect.",
        }],
        "checks": [{"subject": "range", "method": "review", "observation": "examined"}],
        "findings": ["finding-id"],
    });
    // Audit excerpts do not reveal which string contained a map. Exercise
    // identity, list and nested check fields so the next refusal records it.
    for (pointer, field) in [
        ("/batch_id", "batch_id"),
        ("/examined_commits/0", "examined_commits[0]"),
        ("/examined_deliveries/0", "examined_deliveries[0]"),
        ("/checks/0/observation", "checks[0].observation"),
        ("/findings/0", "findings[0]"),
        (
            "/delivery_examinations/0/verdict/findings/0",
            "delivery_examinations[0].verdict.findings[0]",
        ),
    ] {
        let mut malformed = evidence.clone();
        *malformed.pointer_mut(pointer).expect("fixture field") = json!({"id": "wrong shape"});
        let error = put(&malformed.to_string()).expect_err("map in a string field");
        let orbit_common::OrbitError::InvalidInput(message) = error else {
            panic!("expected invalid input, got {error}");
        };
        for expected in [
            field,
            "invalid type: map, expected a string",
            "assigned task",
            "evidence template",
            "re-put",
        ] {
            assert!(
                message.contains(expected),
                "artifact refusal must identify the field, type and recovery ({expected}): {message}"
            );
        }
        assert!(
            task::get_task_artifact(runtime.stored(), &task.id, "automation-coverage.json")
                .expect("read artifact")
                .is_none(),
            "invalid coverage must be refused before attachment: {field}"
        );
    }
    // Wrapping serde must preserve unknown-field and trailing-input refusals.
    let mut unknown = evidence.clone();
    unknown["extra"] = json!(true);
    for malformed in [unknown.to_string(), format!("{evidence} {{}}"), "{".into()] {
        put(&malformed).expect_err("strict JSON evidence parsing");
        assert!(
            task::get_task_artifact(runtime.stored(), &task.id, "automation-coverage.json")
                .expect("read artifact")
                .is_none()
        );
    }
    let content = evidence.to_string();
    put(&content).expect("well-formed completed evidence is stored");
    assert_eq!(
        task::get_task_artifact(runtime.stored(), &task.id, "automation-coverage.json")
            .expect("read artifact")
            .expect("accepted coverage")
            .content,
        content.as_bytes(),
        "valid evidence bytes must be preserved unchanged"
    );
    // Old receipts still decode; acceptance/settlement owns schema-version
    // policy, not the artifact parser.
    let mut legacy = evidence;
    legacy["schema_version"] = json!(1);
    legacy
        .as_object_mut()
        .expect("object")
        .remove("delivery_examinations");
    put(&legacy.to_string()).expect("legacy evidence remains parseable");
}

fn seed_open_delivery_batch_attempt(
    runtime: &orbit_core::runtime::Run,
    machine_id: &str,
    task_id: &str,
) -> orbit_types::workflow::automation::BatchAttempt {
    use chrono::Utc;
    use orbit_types::workflow::automation::{
        AutomationState, BatchAttempt, BatchState, CoverageBatch, CoverageClass, Delivery,
        SourceRevision,
    };

    let now = Utc::now();
    let workspace_id = runtime.base().workspace_id().expect("workspace id");
    let consumer = format!("{machine_id}/{workspace_id}/auto-task/delivery-code-review");
    let revision = SourceRevision {
        commit: "c1".into(),
        tree: "t1".into(),
    };
    let delivery = Delivery {
        key: "pr:owner/repo:1".into(),
        repository: "owner/repo".into(),
        branch: "main".into(),
        before: revision.clone(),
        after: revision.clone(),
        commits: vec!["c1".into()],
        task_ids: vec![],
        unattributed: None,
        evidence_reference: "pull:1".into(),
        evidence_digest: "digest".into(),
        landed_at: now,
    };
    let batch = CoverageBatch {
        schema_version: 1,
        id: "batch-open".into(),
        consumer: consumer.clone(),
        epoch: "epoch".into(),
        repository: "owner/repo".into(),
        branch: "main".into(),
        coverage: CoverageClass::LandedCodeReviewV1,
        from_exclusive: revision.clone(),
        through_inclusive: revision.clone(),
        commits: vec!["c1".into()],
        deliveries: vec![delivery.clone()],
        exclusions: vec![],
        created_at: now,
        max_attempts: 2,
        retry_until: now + chrono::Duration::hours(4),
        security: None,
    };
    let attempt = BatchAttempt {
        batch,
        input_digest: "digest".into(),
        attempt: 1,
        action_key: "automation:batch-open:1".into(),
        action_id: Some(task_id.into()),
        state: BatchState::Admitted,
        reason: None,
        retry_after: None,
        reissue: None,
    };
    let baseline = AutomationState {
        members: None,
        consumer,
        epoch: "epoch".into(),
        trigger: None,
        repository: "owner/repo".into(),
        branch: "main".into(),
        generation: 0,
        baseline: revision.clone(),
        observed: revision.clone(),
        covered: revision,
        pending_commits: vec![],
        pending: vec![],
        waived: vec![],
        excluded: vec![],
        unresolved: Default::default(),
        associations: Default::default(),
        lookup_retries: Default::default(),
        risk_classifications: Default::default(),
        security_lookahead: None,
        active: None,
        stall: None,
    };
    let mut admitted = baseline.clone();
    admitted.generation = 1;
    admitted.pending_commits = vec!["c1".into()];
    admitted.pending = vec![delivery];
    admitted.active = Some(attempt.clone());
    let store = runtime.stored().sqlite_store().expect("automation store");
    assert!(
        store
            .write(|tx| orbit_automation::checkpoint::initialize(tx, &baseline))
            .expect("init state")
    );
    assert!(
        store
            .write(|tx| orbit_automation::checkpoint::commit_state(tx, &baseline, &admitted, None))
            .expect("admit attempt")
    );
    attempt
}

fn delivery_coverage_write_refuses_outside_own_orbit_run_and_accepts_own_run() {
    use crate::admission_audit::tool_support::run_tool_as_operator;
    use orbit_engine::TaskAutomationUpdate;
    use orbit_tools::{ReservationOwnerContext, ToolContext};
    use orbit_types::tool::McpCapability;
    use orbit_types::workflow::automation::{
        COVERAGE_ARTIFACT, EVIDENCE_AUTHORITY_ARTIFACT, ExaminationCheck, evidence_template,
    };
    use std::collections::BTreeSet;

    let (_root, runtime, repo_root) = test_runtime();
    let machine_id = "local-machine";
    let runtime =
        orbit_core::runtime::with_automation_machine_identity(runtime, Some(machine_id.into()));
    let task = create_task(
        &runtime,
        &repo_root,
        "delivery review task",
        "owes delivery coverage",
        TaskStatus::InProgress,
        &[],
    );
    let attempt = seed_open_delivery_batch_attempt(&runtime, machine_id, &task.id);

    let own_run = RunLifecycle::insert_job_run(
        &orbit_core::test_support::EngineHost::new(&runtime),
        "task_local_pipeline",
        1,
        chrono::Utc::now(),
        Some(json!({ "task_id": task.id })),
        None,
    )
    .expect("insert own run");
    let other_run = RunLifecycle::insert_job_run(
        &orbit_core::test_support::EngineHost::new(&runtime),
        "task_local_pipeline",
        1,
        chrono::Utc::now(),
        Some(json!({ "task_id": "ORB-99999" })),
        None,
    )
    .expect("insert other run");
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&runtime),
        &task.id,
        TaskAutomationUpdate {
            job_run_id: Some(own_run.run_id.clone()),
            ..TaskAutomationUpdate::default()
        },
    )
    .expect("bind task run");

    let mut coverage = evidence_template(&attempt);
    coverage.examination_complete = true;
    coverage.checks = vec![ExaminationCheck {
        subject: "src/lib.rs".into(),
        method: "read diff".into(),
        observation: "checked change".into(),
    }];
    coverage.delivery_examinations[0].examined_paths = vec!["src/lib.rs".into()];
    coverage.delivery_examinations[0].rationale =
        "Reviewed the delivered file completely and confirmed no issues.".into();
    let payload = serde_json::to_string(&coverage).expect("serialize coverage");
    let source = repo_root.join("automation-coverage-fixture.json");
    std::fs::write(&source, &payload).expect("write coverage fixture");

    let put_input = json!({
        "id": task.id,
        "source_path": source.to_string_lossy(),
        "path": COVERAGE_ARTIFACT,
        "model": "codex",
    });

    // 1. External session (no Orbit run) is refused before storing anything.
    let external_err = run_tool_as_operator(&runtime, "orbit.task.artifact.put", put_input.clone())
        .expect_err("external coverage write must be refused");
    assert!(
        matches!(external_err, orbit_common::OrbitError::PolicyDenied(_)),
        "expected PolicyDenied, got {external_err}"
    );
    let external_msg = external_err.to_string();
    assert!(
        external_msg.contains("Orbit run")
            && external_msg.contains(&format!("orbit run ship {}", task.id)),
        "refusal must name the task's Orbit run and `orbit run ship <task-id>`: {external_msg}"
    );
    assert!(
        task::get_task_artifact(runtime.stored(), &task.id, COVERAGE_ARTIFACT)
            .expect("read artifact")
            .is_none()
    );

    // 2. A different Orbit run is also refused.
    let other_err = orbit_core::test_support::EngineHost::new(&runtime)
        .run_tool_with_context(
            "orbit.task.artifact.put",
            put_input.clone(),
            ToolContext {
                session_context: ToolSessionContext {
                    effective_capabilities: BTreeSet::from([McpCapability::Agent]),
                    ..ToolSessionContext::default()
                },
                reservation_owner: Some(ReservationOwnerContext {
                    owner_run_id: other_run.run_id,
                    owner_metadata: None,
                }),
                ..ToolContext::default()
            },
        )
        .expect_err("other run coverage write must be refused");
    assert!(
        matches!(other_err, orbit_common::OrbitError::PolicyDenied(_)),
        "expected PolicyDenied, got {other_err}"
    );
    let other_msg = other_err.to_string();
    assert!(
        other_msg.contains("Orbit run")
            && other_msg.contains(&format!("orbit run ship {}", task.id)),
        "refusal must name the task's Orbit run and `orbit run ship <task-id>`: {other_msg}"
    );
    assert!(
        task::get_task_artifact(runtime.stored(), &task.id, COVERAGE_ARTIFACT)
            .expect("read artifact")
            .is_none()
    );

    // 3. The task's own Orbit run succeeds and records the evidence authority.
    orbit_core::test_support::EngineHost::new(&runtime)
        .run_tool_with_context(
            "orbit.task.artifact.put",
            put_input,
            ToolContext {
                session_context: ToolSessionContext {
                    effective_capabilities: BTreeSet::from([McpCapability::Agent]),
                    ..ToolSessionContext::default()
                },
                reservation_owner: Some(ReservationOwnerContext {
                    owner_run_id: own_run.run_id,
                    owner_metadata: None,
                }),
                ..ToolContext::default()
            },
        )
        .expect("task's own run can write coverage");
    std::fs::remove_file(&source).ok();
    assert!(
        task::get_task_artifact(runtime.stored(), &task.id, COVERAGE_ARTIFACT)
            .expect("read coverage")
            .is_some()
    );
    assert!(
        task::get_task_artifact(runtime.stored(), &task.id, EVIDENCE_AUTHORITY_ARTIFACT)
            .expect("read authority")
            .is_some()
    );
}

fn delivery_coverage_write_refuses_mismatched_frozen_identity_and_accepts_correction() {
    use orbit_engine::TaskAutomationUpdate;
    use orbit_tools::{ReservationOwnerContext, ToolContext};
    use orbit_types::tool::McpCapability;
    use orbit_types::workflow::automation::{
        COVERAGE_ARTIFACT, CoverageClass, EVIDENCE_AUTHORITY_ARTIFACT, evidence_template,
    };
    use std::collections::BTreeSet;

    let (_root, runtime, repo_root) = test_runtime();
    let machine_id = "local-machine";
    let runtime =
        orbit_core::runtime::with_automation_machine_identity(runtime, Some(machine_id.into()));
    let task = create_task(
        &runtime,
        &repo_root,
        "delivery review task",
        "owes delivery coverage",
        TaskStatus::InProgress,
        &[],
    );
    let attempt = seed_open_delivery_batch_attempt(&runtime, machine_id, &task.id);
    let own_run = RunLifecycle::insert_job_run(
        &orbit_core::test_support::EngineHost::new(&runtime),
        "task_local_pipeline",
        1,
        chrono::Utc::now(),
        Some(json!({ "task_id": task.id })),
        None,
    )
    .expect("insert own run");
    RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&runtime),
        &task.id,
        TaskAutomationUpdate {
            job_run_id: Some(own_run.run_id.clone()),
            ..TaskAutomationUpdate::default()
        },
    )
    .expect("bind task run");

    let source = repo_root.join("automation-coverage-identity-fixture.json");
    let put = |content: &str| {
        std::fs::write(&source, content).expect("write coverage fixture");
        orbit_core::test_support::EngineHost::new(&runtime).run_tool_with_context(
            "orbit.task.artifact.put",
            json!({
                "id": task.id,
                "source_path": source.to_string_lossy(),
                "path": COVERAGE_ARTIFACT,
                "model": "codex",
            }),
            ToolContext {
                session_context: ToolSessionContext {
                    effective_capabilities: BTreeSet::from([McpCapability::Agent]),
                    ..ToolSessionContext::default()
                },
                reservation_owner: Some(ReservationOwnerContext {
                    owner_run_id: own_run.run_id.clone(),
                    owner_metadata: None,
                }),
                ..ToolContext::default()
            },
        )
    };
    let assert_nothing_stored = |label: &str| {
        assert!(
            task::get_task_artifact(runtime.stored(), &task.id, COVERAGE_ARTIFACT)
                .expect("read coverage")
                .is_none(),
            "{label}: coverage must not be stored"
        );
        assert!(
            task::get_task_artifact(runtime.stored(), &task.id, EVIDENCE_AUTHORITY_ARTIFACT)
                .expect("read authority")
                .is_none(),
            "{label}: authority witness must not be stored"
        );
    };

    // Valid template baseline — intentionally leaves examination incomplete to
    // verify examination rules stay with settlement.
    let base = evidence_template(&attempt);
    let mut cases: Vec<(&str, &str, &str, &str, _)> = vec![];
    let mut e = base.clone();
    e.from_exclusive.commit = "c".into();
    cases.push(("revision_mismatch", "from_exclusive.commit", "c1", "c", e));
    let mut e = base.clone();
    e.schema_version = 1;
    cases.push(("unsupported_schema_version", "schema_version", "2", "1", e));
    let mut e = base.clone();
    e.batch_id = "other-batch".into();
    cases.push((
        "batch_or_attempt_mismatch",
        "batch_id",
        "batch-open",
        "other-batch",
        e,
    ));
    let mut e = base.clone();
    e.consumer = "other-consumer".into();
    cases.push((
        "batch_or_attempt_mismatch",
        "consumer",
        attempt.batch.consumer.as_str(),
        "other-consumer",
        e,
    ));
    let mut e = base.clone();
    e.epoch = "other-epoch".into();
    cases.push((
        "batch_or_attempt_mismatch",
        "epoch",
        "epoch",
        "other-epoch",
        e,
    ));
    let mut e = base.clone();
    e.input_digest = "wrong-digest".into();
    cases.push((
        "batch_or_attempt_mismatch",
        "input_digest",
        "digest",
        "wrong-digest",
        e,
    ));
    let mut e = base.clone();
    e.action_id = "ORB-99999".into();
    cases.push((
        "batch_or_attempt_mismatch",
        "action_id",
        task.id.as_str(),
        "ORB-99999",
        e,
    ));
    let mut e = base.clone();
    e.attempt = 99;
    cases.push(("batch_or_attempt_mismatch", "attempt", "1", "99", e));
    let mut e = base.clone();
    e.coverage = CoverageClass::ScopedSecurityReviewV1;
    cases.push((
        "batch_or_attempt_mismatch",
        "coverage",
        "landed_code_review_v1",
        "scoped_security_review_v1",
        e,
    ));
    let mut e = base.clone();
    e.from_exclusive.tree = "wrong-tree".into();
    cases.push((
        "revision_mismatch",
        "from_exclusive.tree",
        "t1",
        "wrong-tree",
        e,
    ));
    let mut e = base.clone();
    e.through_inclusive.commit = "wrong-commit".into();
    cases.push((
        "revision_mismatch",
        "through_inclusive.commit",
        "c1",
        "wrong-commit",
        e,
    ));
    let mut e = base.clone();
    e.through_inclusive.tree = "wrong-tree".into();
    cases.push((
        "revision_mismatch",
        "through_inclusive.tree",
        "t1",
        "wrong-tree",
        e,
    ));
    let mut both = base.clone();
    both.schema_version = 1;
    both.from_exclusive.commit = "c".into();
    cases.push((
        "unsupported_schema_version",
        "schema_version",
        "2",
        "1",
        both,
    ));

    for (reason, field, expected, given, evidence) in cases {
        let payload = serde_json::to_string(&evidence).expect("serialize coverage");
        let error = put(&payload).expect_err("mismatched identity must be refused");
        let orbit_common::OrbitError::InvalidInput(message) = error else {
            panic!("{field}: expected InvalidInput, got {error}");
        };
        assert!(
            message.contains(reason)
                && message.contains(&format!("`{field}`"))
                && message.contains(&format!("expected `{expected}`"))
                && message.contains(&format!("got `{given}`")),
            "{field}: unexpected refusal message: {message}"
        );
        assert_nothing_stored(field);
    }

    // Malformed JSON from the task's own run still gets the store's field/type refusal.
    let mut malformed = serde_json::to_value(&base).expect("coverage json");
    malformed["batch_id"] = json!({"wrong": true});
    let error = put(&malformed.to_string()).expect_err("malformed json must be refused");
    let orbit_common::OrbitError::InvalidInput(message) = error else {
        panic!("expected InvalidInput for malformed json, got {error}");
    };
    assert!(
        message.contains("batch_id") && message.contains("invalid type: map, expected a string"),
        "malformed refusal must keep path-aware error: {message}"
    );
    assert_nothing_stored("malformed");

    // Corrected file in the same run is accepted even while examination is incomplete.
    let corrected = serde_json::to_string(&base).expect("serialize corrected coverage");
    put(&corrected).expect("corrected coverage must be accepted in the same run");
    std::fs::remove_file(&source).ok();
    assert!(
        task::get_task_artifact(runtime.stored(), &task.id, COVERAGE_ARTIFACT)
            .expect("read coverage")
            .is_some()
    );
    assert!(
        task::get_task_artifact(runtime.stored(), &task.id, EVIDENCE_AUTHORITY_ARTIFACT)
            .expect("read authority")
            .is_some()
    );
}

fn moving_delivery_coverage_task_to_in_progress_outside_orbit_run_warns() {
    use crate::admission_audit::tool_support::run_tool_as_operator;

    let (_root, runtime, repo_root) = test_runtime();
    let machine_id = "local-machine";
    let runtime =
        orbit_core::runtime::with_automation_machine_identity(runtime, Some(machine_id.into()));
    let review_task = create_task(
        &runtime,
        &repo_root,
        "delivery review task",
        "owes delivery coverage",
        TaskStatus::Backlog,
        &[],
    );
    seed_open_delivery_batch_attempt(&runtime, machine_id, &review_task.id);

    let updated = run_tool_as_operator(
        &runtime,
        "orbit.task.update",
        json!({"id": review_task.id, "status": "in-progress"}),
    )
    .expect("moving delivery-coverage task to in-progress outside Orbit run succeeds");
    assert_eq!(updated["status"], "in-progress");
    assert_eq!(
        task::get_task(runtime.stored(), &review_task.id)
            .expect("task")
            .status,
        TaskStatus::InProgress
    );
    let warnings = updated["warnings"]
        .as_array()
        .expect("warnings array present");
    assert!(
        warnings.iter().any(|warning| {
            warning.as_str().is_some_and(|text| {
                text.contains("Orbit run")
                    && text.contains(&format!("orbit run ship {}", review_task.id))
            })
        }),
        "expected guidance warning naming task's Orbit run and `orbit run ship`, got {warnings:?}"
    );

    // An ordinary task without an open delivery batch attempt emits no such warning.
    let ordinary = create_task(
        &runtime,
        &repo_root,
        "ordinary task",
        "no delivery coverage",
        TaskStatus::Backlog,
        &[],
    );
    let ordinary_updated = run_tool_as_operator(
        &runtime,
        "orbit.task.update",
        json!({"id": ordinary.id, "status": "in-progress"}),
    )
    .expect("ordinary task in-progress");
    assert!(
        ordinary_updated.get("warnings").is_none(),
        "ordinary task should not carry coverage warning: {ordinary_updated}"
    );
}

// A missing file beneath an existing directory was previously refused by
// task.add even though callers intended to create it.
fn missing_file_context_records_creation_intent() {
    use crate::admission_audit::tool_support::run_tool_as_operator;
    let (_root, runtime, repo_root) = test_runtime();
    std::fs::create_dir(repo_root.join("src")).expect("create parent");
    let add = |selector: &str, allow: bool| {
        run_tool_as_operator(
            &runtime,
            "orbit.task.add",
            json!({
                "title": "Creation selector", "description": "Create a file",
                "complexity": "low", "context_files": [selector],
                "workspace": repo_root.to_string_lossy(), "allow_missing_context": allow
            }),
        )
    };
    let created = add("file:src/new.rs", false).expect("existing parent accepted");
    assert_eq!(created["context_files"], json!(["file:src/new.rs"]));
    assert!(
        created["warnings"]
            .as_array()
            .expect("warnings")
            .iter()
            .any(|w| w.as_str().is_some_and(|w| w.contains("file:src/new.rs")))
    );
    let id = created["id"].as_str().expect("task id");
    let history = task::get_task_history(runtime.stored(), id).expect("history");
    assert!(history.iter().any(|h| {
        h.event == "context_creation_authorized"
            && h.note
                .as_deref()
                .is_some_and(|n| n.contains("file:src/new.rs"))
    }));
    let updated = run_tool_as_operator(
        &runtime,
        "orbit.task.update",
        json!({
            "id": id, "context_files": ["file:src/new.rs", "file:src/other.rs"]
        }),
    )
    .expect("update accepts another missing file");
    assert!(
        updated["warnings"]
            .as_array()
            .expect("warnings")
            .iter()
            .any(|w| w.as_str().is_some_and(|w| w.contains("file:src/other.rs")))
    );
    let error = add("file:absent/new.rs", false)
        .expect_err("missing parent refused")
        .to_string();
    assert!(
        error.contains("does not resolve to an existing in-workspace target"),
        "{error}"
    );
    add("file:absent/new.rs", true).expect("explicit override still accepts missing parents");
}

// Filing-time selector checks screen the registered checkout first, then a
// recognized caller worktree when needed. If local checks leave an anchor
// missing or wrong-kind, the fetched `origin/<base>` tree resolves it when it
// contains the expected kind. The owner checkout can lag that fetched base
// tip, and the check never fetches or moves either checkout.
fn selectors_resolve_against_the_fetched_base_tip_when_the_checkout_lags() {
    use crate::admission_audit::tool_support::run_tool_as_operator;
    let (_root, runtime, repo_root) = test_runtime();
    let repo = git2::Repository::init(&repo_root).expect("init repo");
    let signature = git2::Signature::now("Orbit Test", "orbit@example.com").expect("signature");
    let commit = |files: &[&str], update_ref: &str, parents: &[&git2::Commit<'_>]| {
        let mut index = repo.index().expect("index");
        for file in files {
            index.add_path(std::path::Path::new(file)).expect("stage");
        }
        index.write().expect("write index");
        let tree = repo
            .find_tree(index.write_tree().expect("write tree"))
            .expect("tree");
        let message = "fixture";
        repo.commit(
            Some(update_ref),
            &signature,
            &signature,
            message,
            &tree,
            parents,
        )
        .expect("commit")
    };
    let write = |path: &str| {
        let full = repo_root.join(path);
        std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        std::fs::write(full, b"// fixture\n").expect("write");
    };
    write("src/main.rs");
    write("becomes_file/child.rs");
    write("becomes_dir");
    let old = commit(
        &["src/main.rs", "becomes_file/child.rs", "becomes_dir"],
        "refs/heads/main",
        &[],
    );
    repo.set_head("refs/heads/main").expect("head");
    let old_commit = repo.find_commit(old).expect("old commit");
    std::fs::remove_dir_all(repo_root.join("becomes_file")).expect("remove old directory");
    std::fs::remove_file(repo_root.join("becomes_dir")).expect("remove old file");
    let mut index = repo.index().expect("index");
    index
        .remove_path(std::path::Path::new("becomes_file/child.rs"))
        .expect("remove old child");
    index
        .remove_path(std::path::Path::new("becomes_dir"))
        .expect("remove old file");
    index.write().expect("write index");
    write("becomes_file");
    write("becomes_dir/child.rs");
    write("crates/new/lib.rs");
    let base = commit(
        &[
            "src/main.rs",
            "crates/new/lib.rs",
            "becomes_file",
            "becomes_dir/child.rs",
        ],
        "refs/remotes/origin/main",
        &[&old_commit],
    );
    std::fs::remove_dir_all(repo_root.join("crates")).expect("rewind the checkout");
    std::fs::remove_file(repo_root.join("becomes_file")).expect("rewind file");
    std::fs::remove_dir_all(repo_root.join("becomes_dir")).expect("rewind directory");
    write("becomes_file/child.rs");
    write("becomes_dir");
    repo.reset(old_commit.as_object(), git2::ResetType::Mixed, None)
        .expect("rewind index");
    write("src/unpushed.rs");

    let file = |selector: &str, allow: bool| {
        run_tool_as_operator(
            &runtime,
            "orbit.task.add",
            json!({
                "title": "Base selector", "description": "Edit a file",
                "complexity": "low", "context_files": [selector],
                "workspace": repo_root.to_string_lossy(), "allow_missing_context": allow
            }),
        )
    };
    for selector in [
        "file:crates/new/lib.rs",
        "dir:crates/new",
        "file:src/unpushed.rs",
        "file:becomes_file",
        "dir:becomes_dir",
    ] {
        let task = file(selector, false).unwrap_or_else(|e| panic!("`{selector}`: {e}"));
        assert_eq!(task["context_files"], json!([selector]));
        let id = task["id"].as_str().expect("task id");
        let history = task::get_task_history(runtime.stored(), id).expect("history");
        assert!(
            history
                .iter()
                .all(|h| h.event != "context_creation_authorized"),
            "an existing target must not mint a creation grant: {selector}"
        );
    }
    let task = file("file:src/main.rs", false).expect("add");
    for selector in ["file:becomes_file", "dir:becomes_dir", "dir:crates/new"] {
        run_tool_as_operator(
            &runtime,
            "orbit.task.update",
            json!({"id": task["id"], "context_files": [selector]}),
        )
        .expect("update accepts a base selector");
    }

    for selector in ["file:crates/old/gone.rs", "dir:crates/old"] {
        let error = file(selector, false)
            .expect_err("missing everywhere")
            .to_string();
        assert!(
            error.contains("does not resolve to an existing in-workspace target")
                && error.contains("allow_missing_context"),
            "{error}"
        );
    }
    for selector in [
        "file:crates",
        "dir:crates/new/lib.rs",
        "dir:becomes_file/child.rs",
    ] {
        for allow in [false, true] {
            let error = file(selector, allow)
                .expect_err("wrong kind on add")
                .to_string();
            assert!(error.contains("file/directory kind"), "{error}");
            let error = run_tool_as_operator(
                &runtime,
                "orbit.task.update",
                json!({
                    "id": task["id"], "context_files": [selector],
                    "allow_missing_context": allow
                }),
            )
            .expect_err("wrong kind on update")
            .to_string();
            assert!(error.contains("file/directory kind"), "{error}");
        }
    }
    let id = task["id"].as_str().expect("task id");
    assert!(
        task::get_task_history(runtime.stored(), id)
            .expect("history")
            .iter()
            .all(|h| { h.event != "context_creation_authorized" })
    );
    assert_eq!(
        task::get_task(runtime.stored(), id)
            .expect("task")
            .context_files,
        ["dir:crates/new"]
    );

    assert_eq!(repo.head().expect("head").target(), Some(old));
    assert_eq!(
        repo.refname_to_id("refs/remotes/origin/main").expect("ref"),
        base
    );
    assert!(!repo_root.join("crates").exists());
    assert!(!repo_root.join(".git/FETCH_HEAD").exists());
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    task_artifacts_retain_trusted_local_provenance_and_reject_ssh_mcp_attribution_scenarios,
    task_artifacts_retain_trusted_local_provenance_and_reject_ssh_mcp_attribution,
    artifact_put_refuses_malformed_coverage_evidence_with_the_parse_error,
    delivery_coverage_write_refuses_outside_own_orbit_run_and_accepts_own_run,
    delivery_coverage_write_refuses_mismatched_frozen_identity_and_accepts_correction,
    moving_delivery_coverage_task_to_in_progress_outside_orbit_run_warns,
    missing_file_context_records_creation_intent,
    selectors_resolve_against_the_fetched_base_tip_when_the_checkout_lags
);

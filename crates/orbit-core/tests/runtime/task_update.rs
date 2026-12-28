//! Task writes scrub prose and reject invalid artifacts atomically [ORB-14345].

use orbit_common::OrbitError;
use orbit_core::app::task;
use orbit_core::app::task::TaskStartRequest;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_types::task::{TaskArtifact, TaskComplexity, TaskStatus};
use orbit_types::workflow::REVIEW_REPORT_HISTORY_ARTIFACT;
use orbit_types::workflow::automation::{COVERAGE_ARTIFACT, EVIDENCE_AUTHORITY_ARTIFACT};

fn activity_updates_refuse_replica_writes_and_preserve_owner_updates() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let owner = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &owner,
        TaskAddParams {
            title: "Activity coordination fence".into(),
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
    )
    .unwrap();
    let before = task::get_task(owner.stored(), &task.id).unwrap();
    let history = task::get_task_history(owner.stored(), &task.id).unwrap();
    let comments = task::get_task_comments(owner.stored(), &task.id).unwrap();
    let replica = orbit_core::runtime::with_coordination_write_owner(
        owner.clone(),
        Some("owner-machine".into()),
    );
    let ordinary_refusal = task::update_task_with_identity(
        &replica,
        &task.id,
        TaskUpdateParams::default(),
        None,
        None,
    )
    .expect_err("ordinary task writes must refuse the replica");
    let update = orbit_engine::TaskActivityUpdate {
        status: TaskStatus::Review,
        expected_status: TaskStatus::InProgress,
        execution_summary: Some("Activity summary".into()),
        comment: Some("Activity comment".into()),
        note: Some("Activity transition".into()),
        status_decision: None,
        agent: None,
        model: Some("codex".into()),
        calling_run_id: None,
    };
    for result in [
        task::update_task_from_activity(&replica, &task.id, update.clone()),
        orbit_engine::RunLifecycle::update_task_from_activity(
            &orbit_core::test_support::EngineHost::new(&replica),
            &task.id,
            update.clone(),
        ),
    ] {
        let error = result.expect_err("activity updates must refuse the replica");
        let OrbitError::CapabilityRefused(reason) = &error else {
            panic!("expected the replica capability refusal, got {error:?}");
        };
        assert!(
            reason.contains("owner-machine"),
            "refusal must name the owner"
        );
        assert_eq!(error.to_string(), ordinary_refusal.to_string());
    }
    let persisted = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    assert_eq!(
        task::get_task(persisted.stored(), &task.id).unwrap(),
        before
    );
    assert_eq!(
        task::get_task_history(persisted.stored(), &task.id).unwrap(),
        history
    );
    assert_eq!(
        task::get_task_comments(persisted.stored(), &task.id).unwrap(),
        comments
    );

    orbit_engine::RunLifecycle::update_task_from_activity(
        &orbit_core::test_support::EngineHost::new(&owner),
        &task.id,
        update,
    )
    .expect("the owner host can apply the same activity update");
    let persisted = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let updated = task::get_task(persisted.stored(), &task.id).unwrap();
    assert_eq!(updated.status, TaskStatus::Review);
    assert_eq!(updated.execution_summary, "Activity summary");
    assert_eq!(
        task::get_task_comments(persisted.stored(), &task.id)
            .unwrap()
            .len(),
        comments.len() + 1
    );
    assert!(
        task::get_task_history(persisted.stored(), &task.id)
            .unwrap()
            .iter()
            .any(|event| event.to_status == Some(TaskStatus::Review)
                && event.note.as_deref() == Some("Activity transition"))
    );
}

fn guarded_start_and_activity_notes_redact_before_persistence() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Guarded start redaction".into(),
            complexity: TaskComplexity::Low,
            ..Default::default()
        },
    )
    .unwrap();
    let token = format!("glpat-{}", "c".repeat(20));
    let text = format!("diagnostic {token}");
    let safe = "diagnostic [REDACTED_SECRET]";
    task::start_task_with_identity_and_crew(
        &runtime,
        &task.id,
        TaskStartRequest {
            note: Some(text.clone()),
            comment: Some(text.clone()),
            agent: None,
            model: Some("codex".into()),
            operator: false,
            crew_override: None,
            plan: Some(text.clone()),
            field_edits: TaskUpdateParams {
                title: Some(text.clone()),
                description: Some(text.clone()),
                acceptance_criteria: Some(vec![text.clone()]),
                execution_summary: Some(text.clone()),
                ..Default::default()
            },
            artifact_owner: None,
        },
    )
    .unwrap();
    task::update_task_from_activity(
        &runtime,
        &task.id,
        orbit_engine::TaskActivityUpdate {
            status: TaskStatus::Review,
            expected_status: TaskStatus::InProgress,
            execution_summary: Some(text.clone()),
            comment: Some(text.clone()),
            note: Some(text),
            status_decision: None,
            agent: None,
            model: Some("codex".into()),
            calling_run_id: None,
        },
    )
    .unwrap();
    let persisted = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let updated = task::get_task(persisted.stored(), &task.id).unwrap();
    assert_eq!(updated.status, TaskStatus::Review);
    assert_eq!(updated.title, safe);
    assert_eq!(updated.description, safe);
    assert_eq!(updated.plan, safe);
    assert_eq!(updated.execution_summary, safe);
    assert_eq!(updated.acceptance_criteria, [safe]);
    let comments = task::get_task_comments(persisted.stored(), &task.id).unwrap();
    assert_eq!(comments.len(), 2);
    assert!(comments.iter().all(|comment| comment.message == safe));
    let history = task::get_task_history(persisted.stored(), &task.id).unwrap();
    for target in [TaskStatus::Backlog, TaskStatus::Review] {
        assert!(history.iter().any(|event| event.to_status == Some(target)
            && event.note.as_deref() == Some(safe)), "transition note must be scrubbed");
    }
}

fn rejected_artifacts_leave_status_document_and_history_unchanged() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Artifact rejection fixture".into(),
            description: "Original document".into(),
            acceptance_criteria: vec!["Rejected updates persist nothing.".into()],
            plan: "Exercise task updates.".into(),
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Review),
            ..Default::default()
        },
    )
    .unwrap();
    let before = task::get_task(runtime.stored(), &task.id).unwrap();
    let history = task::get_task_history(runtime.stored(), &task.id).unwrap();
    let comments = task::get_task_comments(runtime.stored(), &task.id).unwrap();
    let payload = TaskUpdateParams {
        status: Some(TaskStatus::Done),
        description: Some("Replacement document".into()),
        execution_summary: Some("Completed the fixture.".into()),
        comment: Some("Record completion.".into()),
        ..Default::default()
    };

    for path in [
        "../escape.txt",
        "/absolute.txt",
        EVIDENCE_AUTHORITY_ARTIFACT,
        REVIEW_REPORT_HISTORY_ARTIFACT,
        COVERAGE_ARTIFACT,
    ] {
        let mut rejected = payload.clone();
        rejected.upsert_artifacts = vec![
            TaskArtifact::from_text("notes/valid.txt", "valid first artifact"),
            TaskArtifact::from_text(path, "not json"),
        ];
        let error = task::update_task_with_identity(
            &runtime,
            &task.id,
            rejected,
            None,
            Some("codex".into()),
        )
        .expect_err("invalid artifact must refuse the update");
        assert!(
            matches!(error, OrbitError::InvalidInput(_)),
            "{path}: {error}"
        );

        // Reopen the public runtime to check durable state, including metadata,
        // status, document fields, events, comments and the artifact manifest.
        let persisted = orbit_core::composition::from_roots(&global, &workspace).unwrap();
        assert_eq!(
            task::get_task(persisted.stored(), &task.id).unwrap(),
            before,
            "{path}"
        );
        assert_eq!(
            task::get_task_history(persisted.stored(), &task.id).unwrap(),
            history,
            "{path}"
        );
        assert_eq!(
            task::get_task_comments(persisted.stored(), &task.id).unwrap(),
            comments,
            "{path}"
        );
        assert!(
            task::get_task_artifact_manifest(persisted.stored(), &task.id)
                .unwrap()
                .is_empty(),
            "{path}"
        );
    }

    // The same transition and document/history edits succeed with valid
    // artifacts, proving the refusals above reach artifact validation.
    let mut accepted = payload;
    accepted.upsert_artifacts = vec![TaskArtifact::from_text(
        "notes/valid.txt",
        "accepted artifact",
    )];
    task::update_task_with_identity(&runtime, &task.id, accepted, None, Some("codex".into()))
        .expect("valid artifacts permit the combined update");
    let persisted = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let updated = task::get_task(persisted.stored(), &task.id).unwrap();
    assert_eq!(updated.status, TaskStatus::Done);
    assert_eq!(updated.description, "Replacement document");
    assert_eq!(updated.execution_summary, "Completed the fixture.");
    assert!(
        task::get_task_history(persisted.stored(), &task.id)
            .unwrap()
            .len()
            > history.len()
    );
    assert_eq!(
        task::get_task_comments(persisted.stored(), &task.id)
            .unwrap()
            .len(),
        comments.len() + 1
    );
    assert_eq!(
        task::get_task_artifact(persisted.stored(), &task.id, "notes/valid.txt")
            .unwrap()
            .unwrap()
            .content,
        b"accepted artifact",
    );
}

fn automation_persists_returned_summary_crew_and_run_history_without_status_change() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Returned summary persistence".into(),
            plan: "Validate the unchanged tree.".into(),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    orbit_engine::RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&runtime),
        &task.id,
        orbit_engine::TaskAutomationUpdate {
            expected_status: Some(TaskStatus::Backlog),
            execution_summary: Some("Outcome: success\nValidated the unchanged tree.".into()),
            implemented_by: Some("fixture-crew".into()),
            status_event: Some("execution_summary_persisted".into()),
            status_note: Some("persisted returned summary from run fixture-run".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let persisted = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let updated = task::get_task(persisted.stored(), &task.id).unwrap();
    assert_eq!(updated.status, TaskStatus::Backlog);
    assert_eq!(
        updated.execution_summary,
        "Outcome: success\nValidated the unchanged tree."
    );
    assert_eq!(updated.implemented_by.as_deref(), Some("fixture-crew"));
    assert!(
        task::get_task_history(persisted.stored(), &task.id)
            .unwrap()
            .iter()
            .any(|event| event.event == "execution_summary_persisted"
                && event.note.as_deref()
                    == Some("persisted returned summary from run fixture-run"))
    );
}

fn pr_status_updates_share_admission_and_trim_before_storage() {
    use serde_json::json;

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Review decision admission".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let before = task::get_task(runtime.stored(), &task.id).unwrap();
    let history = task::get_task_history(runtime.stored(), &task.id).unwrap();
    let comments = task::get_task_comments(runtime.stored(), &task.id).unwrap();
    let error = orbit_core::adapter::command::execute_tool_command(
        &runtime,
        "orbit.task.update",
        json!({
            "id": task.id, "pr_status": "aproved", "title": "must not persist",
            "comment": "must not persist", "model": "codex"
        }),
        None,
        Some("codex".into()),
    )
    .expect_err("MCP typo must be refused atomically");
    assert!(matches!(error, OrbitError::InvalidInput(_)), "{error}");
    assert!(
        error.to_string().contains("unknown PR status 'aproved'"),
        "{error}"
    );
    assert_eq!(task::get_task(runtime.stored(), &task.id).unwrap(), before);
    assert_eq!(
        task::get_task_history(runtime.stored(), &task.id).unwrap(),
        history
    );
    assert_eq!(
        task::get_task_comments(runtime.stored(), &task.id).unwrap(),
        comments
    );

    for (value, normalized) in [
        ("approve", "APPROVED"),
        ("approved", "APPROVED"),
        ("request-changes", "CHANGES_REQUESTED"),
        ("request_changes", "CHANGES_REQUESTED"),
        ("changes-requested", "CHANGES_REQUESTED"),
        ("changes_requested", "CHANGES_REQUESTED"),
        (" APPROVED ", "APPROVED"),
        (" ApPrOvEd ", "APPROVED"),
        (" ReQuEsT-ChAnGeS ", "CHANGES_REQUESTED"),
        ("", ""),
        ("   ", ""),
    ] {
        assert_eq!(
            orbit_engine::normalize_review_decision(value),
            normalized,
            "{value:?}"
        );
        if value.trim().is_empty() {
            task::update_task_with_identity(
                &runtime,
                &task.id,
                TaskUpdateParams {
                    pr_status: Some(Some("approve".into())),
                    ..Default::default()
                },
                None,
                None,
            )
            .unwrap();
        }
        orbit_core::adapter::command::execute_tool_command(
            &runtime,
            "orbit.task.update",
            json!({
                "id": task.id, "pr_status": value, "model": "codex"
            }),
            None,
            Some("codex".into()),
        )
        .unwrap();
        let expected = (!value.trim().is_empty()).then(|| value.trim().to_string());
        assert_eq!(
            task::get_task(runtime.stored(), &task.id)
                .unwrap()
                .pr_status,
            expected,
            "MCP {value:?}"
        );
        // The direct runtime boundary must not depend on adapter parsing.
        if value.trim().is_empty() {
            task::update_task_with_identity(
                &runtime,
                &task.id,
                TaskUpdateParams {
                    pr_status: Some(Some("approve".into())),
                    ..Default::default()
                },
                None,
                None,
            )
            .unwrap();
        }
        task::update_task_with_identity(
            &runtime,
            &task.id,
            TaskUpdateParams {
                pr_status: Some(Some(value.into())),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            task::get_task(runtime.stored(), &task.id)
                .unwrap()
                .pr_status,
            expected,
            "runtime {value:?}"
        );
    }
    orbit_core::adapter::command::execute_tool_command(
        &runtime,
        "orbit.task.update",
        json!({
            "id": task.id, "pr_status": "approve", "model": "codex"
        }),
        None,
        Some("codex".into()),
    )
    .unwrap();
    task::update_task_with_identity(
        &runtime,
        &task.id,
        TaskUpdateParams {
            pr_status: Some(None),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .unwrap()
            .pr_status,
        None
    );
}

fn muse_identity_is_accepted_and_mismatches_refused() {
    use serde_json::json;

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Muse provenance fixture".into(),
            ..Default::default()
        },
    )
    .unwrap();

    for (input, message) in [
        (
            json!({"id": task.id, "comment": "bare family", "model": "muse"}),
            "bare family",
        ),
        (
            json!({"id": task.id, "comment": "full model", "model": "muse-wonder-1.0"}),
            "full model",
        ),
    ] {
        orbit_core::adapter::command::execute_tool_command(
            &runtime,
            "orbit.task.update",
            input,
            None,
            None,
        )
        .unwrap_or_else(|error| panic!("muse identity must be accepted: {error}"));
        let comments = task::get_task_comments(runtime.stored(), &task.id).unwrap();
        let comment = comments
            .iter()
            .find(|comment| comment.message == message)
            .expect("muse comment must persist");
        // Bare family records `muse`; a full model string keeps its model
        // label, which must still resolve to the muse family.
        let expected_by = if message == "bare family" {
            "muse"
        } else {
            "muse-wonder-1.0"
        };
        assert_eq!(comment.by, expected_by, "{message}");
        assert_eq!(
            orbit_types::identity::agent_from_model(&comment.by),
            Some("muse"),
            "{message} must record the muse family"
        );
    }

    // The matching agent/model pair reaches the same validator through the
    // direct runtime identity API (the tool surface carries only `model`).
    task::update_task_with_identity(
        &runtime,
        &task.id,
        TaskUpdateParams {
            comment: Some("matching pair".into()),
            ..Default::default()
        },
        Some("muse".into()),
        Some("muse-wonder-1.0".into()),
    )
    .expect("matching muse agent/model pair must be accepted");
    assert!(
        task::get_task_comments(runtime.stored(), &task.id)
            .unwrap()
            .iter()
            .any(|comment| comment.message == "matching pair"
                && orbit_types::identity::agent_from_model(&comment.by) == Some("muse"))
    );

    let before = task::get_task_comments(runtime.stored(), &task.id).unwrap();
    let mismatch = task::update_task_with_identity(
        &runtime,
        &task.id,
        TaskUpdateParams {
            comment: Some("must not persist".into()),
            ..Default::default()
        },
        Some("muse".into()),
        Some("claude".into()),
    )
    .expect_err("muse agent with a claude model must be refused");
    assert!(
        mismatch.to_string().contains("does not match"),
        "{mismatch}"
    );
    let unknown = orbit_core::adapter::command::execute_tool_command(
        &runtime,
        "orbit.task.update",
        json!({"id": task.id, "comment": "must not persist", "model": "llama"}),
        None,
        None,
    )
    .expect_err("unknown family must be refused");
    assert!(
        unknown
            .to_string()
            .contains("not a canonical agent family (codex, claude, gemini, grok, muse)"),
        "{unknown}"
    );
    assert_eq!(
        task::get_task_comments(runtime.stored(), &task.id).unwrap(),
        before
    );
}

fn tag_changes_record_previous_and_new_tags_in_history() {
    use orbit_types::task::{TAGS_CHANGED_EVENT, TagsChanged, tags_at};

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Tag history fixture".into(),
            tags: vec!["audit-work".into()],
            ..Default::default()
        },
    )
    .unwrap();
    // A write that leaves the tags alone records no tag change.
    task::update_task_with_identity(
        &runtime,
        &task.id,
        TaskUpdateParams {
            comment: Some("no retag".into()),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    task::update_task_with_identity(
        &runtime,
        &task.id,
        TaskUpdateParams {
            tags: Some(vec!["no-diff-expected".into()]),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    let persisted = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let history = task::get_task_history(persisted.stored(), &task.id).unwrap();
    let changes: Vec<TagsChanged> = history
        .iter()
        .filter(|entry| entry.event == TAGS_CHANGED_EVENT)
        .map(|entry| {
            TagsChanged::from_entry(entry)
                .unwrap()
                .expect("tags_changed entry carries its lists")
        })
        .collect();
    assert_eq!(
        changes,
        [TagsChanged {
            previous: vec!["audit-work".into()],
            tags: vec!["no-diff-expected".into()],
        }],
        "one retag records exactly one previous/new pair"
    );
    let current = task::get_task(persisted.stored(), &task.id).unwrap().tags;
    let filed_at = history.first().unwrap().at;
    assert_eq!(
        tags_at(&history, &current, filed_at),
        ["audit-work"],
        "replay before the retag reads the filed tags"
    );
    assert_eq!(
        tags_at(&history, &current, chrono::Utc::now()),
        ["no-diff-expected"],
        "replay after the retag reads the new tags"
    );
}

fn claim_refused_start_leaves_document_status_history_and_artifacts_unchanged() {
    use orbit_store::contract::{
        AdmissionRunContext, ExecutionClaim, ExecutionClaimPhase, ExecutionLocation,
    };
    use serde_json::json;

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let repo = root.path().join("repo");
    let workspace = repo.join(".orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(repo.join("shared.txt"), "fixture\n").unwrap();
    std::fs::write(repo.join("free.txt"), "fixture\n").unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();

    let holder = task::add_task(
        &runtime,
        TaskAddParams {
            title: "claim holder".into(),
            plan: "Hold the shared footprint.".into(),
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::InProgress),
            context_files: vec!["file:shared.txt".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let claim = ExecutionClaim {
        claim_id: "claim-refused-start".into(),
        task_id: holder.id.clone(),
        request_id: "req-refused-start".into(),
        executed_on: ExecutionLocation {
            machine_id: "machine-1".into(),
            machine_name: None,
        },
        run_context: AdmissionRunContext {
            run_id: "jrun-holder-refused-start".into(),
            job_name: "test-job".into(),
            machine_name: None,
        },
        footprint: vec!["file:shared.txt".into()],
        reservation_id: "res-refused-start".into(),
        reservation_expires_at: (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc3339(),
        phase: ExecutionClaimPhase::Running,
        repair: None,
    };
    let workspace_id = runtime.base().workspace_id().unwrap();
    let connection =
        rusqlite::Connection::open(runtime.base().global_root().join("orbit.db")).unwrap();
    connection
        .execute(
            "INSERT INTO task_coordination_rows(workspace_id, kind, row_id, payload_json, journal_id, created_at)
             VALUES (?1, 'distributed-execution-claim-v1', ?2, ?3, 'fixture', ?4)",
            rusqlite::params![
                workspace_id,
                claim.claim_id,
                serde_json::to_string(&claim).unwrap(),
                chrono::Utc::now().to_rfc3339()
            ],
        )
        .unwrap();
    drop(connection);

    let target = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Original title".into(),
            description: "Original document".into(),
            plan: "Original plan.".into(),
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Backlog),
            context_files: vec!["file:shared.txt".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let before = task::get_task(runtime.stored(), &target.id).unwrap();
    let history = task::get_task_history(runtime.stored(), &target.id).unwrap();
    let comments = task::get_task_comments(runtime.stored(), &target.id).unwrap();

    // The reported path: `orbit.task.update` into in-progress (the screened
    // start) carrying title and plan edits.
    let refusal = orbit_core::adapter::command::execute_tool_command(
        &runtime,
        "orbit.task.update",
        json!({
            "id": target.id, "status": "in-progress",
            "title": "Refused title", "plan": "Refused plan.", "model": "claude"
        }),
        None,
        Some("claude".into()),
    )
    .expect_err("a start overlapping a protecting claim must be refused");
    assert!(
        refusal
            .to_string()
            .contains("task footprint overlaps an execution claim")
            && refusal.to_string().contains(&holder.id)
            && refusal.to_string().contains("jrun-holder-refused-start"),
        "the refusal must name the overlapping claim: {refusal}"
    );

    // The same refusal through the direct start API must also keep a
    // companion artifact from landing.
    let artifact_refusal = task::start_task_with_identity_and_crew(
        &runtime,
        &target.id,
        TaskStartRequest {
            note: None,
            comment: None,
            agent: None,
            model: Some("claude".into()),
            operator: false,
            crew_override: None,
            plan: Some("Refused plan.".into()),
            field_edits: TaskUpdateParams {
                title: Some("Refused title".into()),
                upsert_artifacts: vec![TaskArtifact::from_text(
                    "notes/refused.txt",
                    "must not persist",
                )],
                ..Default::default()
            },
            artifact_owner: None,
        },
    )
    .expect_err("a direct start overlapping a protecting claim must be refused");
    assert!(
        artifact_refusal
            .to_string()
            .contains("task footprint overlaps an execution claim"),
        "{artifact_refusal}"
    );

    let persisted = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    assert_eq!(
        task::get_task(persisted.stored(), &target.id).unwrap(),
        before
    );
    assert_eq!(
        task::get_task(persisted.stored(), &target.id)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );
    assert_eq!(
        task::get_task_history(persisted.stored(), &target.id).unwrap(),
        history
    );
    assert_eq!(
        task::get_task_comments(persisted.stored(), &target.id).unwrap(),
        comments
    );
    assert!(
        task::get_task_artifact_manifest(persisted.stored(), &target.id)
            .unwrap()
            .is_empty(),
        "a refused start must not persist companion artifacts"
    );

    // A combined start on an unclaimed footprint still persists every edit.
    let free = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Free original".into(),
            plan: "Free original plan.".into(),
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Backlog),
            context_files: vec!["file:free.txt".into()],
            ..Default::default()
        },
    )
    .unwrap();
    orbit_core::adapter::command::execute_tool_command(
        &runtime,
        "orbit.task.update",
        json!({
            "id": free.id, "status": "in-progress",
            "title": "Free started", "plan": "Free started plan.", "model": "claude"
        }),
        None,
        Some("claude".into()),
    )
    .expect("a combined start without a claim overlap must succeed");
    let persisted = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let started = task::get_task(persisted.stored(), &free.id).unwrap();
    assert_eq!(started.status, TaskStatus::InProgress);
    assert_eq!(started.title, "Free started");
    assert_eq!(started.plan, "Free started plan.");
}

/// Deleting a task outside `proposed` or `rejected` carries the structured
/// force-overridable code and the task's status, writes nothing, and `force`
/// still deletes it.
fn delete_outside_proposed_or_rejected_carries_the_force_overridable_code() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Delete guard".into(),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();

    let refused = task::delete_task_guarded(runtime.stored(), &task.id, false)
        .expect_err("delete must refuse");
    let refusal = refused.force_overridable().expect("typed refusal");
    assert_eq!(
        refusal.kind,
        orbit_common::ForceOverridableKind::DeleteOutsideProposedOrRejected
    );
    assert_eq!(refusal.task_status.as_deref(), Some("backlog"));
    assert_eq!(
        task::get_task(runtime.stored(), &task.id).unwrap().status,
        TaskStatus::Backlog,
        "a refused delete writes nothing"
    );

    task::delete_task_guarded(runtime.stored(), &task.id, true).expect("force deletes");
    assert!(
        matches!(
            task::get_task(runtime.stored(), &task.id),
            Err(OrbitError::NotFound { .. })
        ),
        "the forced delete removed the task"
    );
}

/// A full show reads the bundle once, a missing id does not list the
/// workspace, and a title-only update stays within two canonical bundle reads.
fn show_and_title_update_bound_bundle_reads() {
    use serde_json::json;

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Read once".into(),
            description: "No pilot receipt.".into(),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();

    let canonical = orbit_core::test_support::canonical_bundle_reads();
    let listing = orbit_core::test_support::listing_bundle_reads();
    let shown = orbit_core::adapter::command::execute_tool_command(
        &runtime,
        "orbit.task.show",
        json!({"id": task.id}),
        None,
        None,
    )
    .expect("show");
    assert_eq!(shown["id"], task.id);
    assert_eq!(shown["title"], "Read once");
    assert_eq!(
        orbit_core::test_support::canonical_bundle_reads() - canonical,
        1,
        "a full show without a pilot receipt reads the bundle once"
    );
    assert_eq!(
        orbit_core::test_support::listing_bundle_reads() - listing,
        0,
        "a full show does not take the listing path"
    );

    let canonical = orbit_core::test_support::canonical_bundle_reads();
    let listing = orbit_core::test_support::listing_bundle_reads();
    let missing = orbit_core::adapter::command::execute_tool_command(
        &runtime,
        "orbit.task.show",
        json!({"id": "ORB-99999"}),
        None,
        None,
    )
    .expect_err("missing id");
    assert!(
        matches!(missing, OrbitError::NotFound { .. }),
        "missing show stays not-found, got {missing}"
    );
    assert_eq!(
        orbit_core::test_support::listing_bundle_reads() - listing,
        0,
        "a missing show must not list the workspace"
    );
    let missing_reads = orbit_core::test_support::canonical_bundle_reads() - canonical;
    assert!(
        missing_reads <= 1,
        "a missing show reads at most one bundle, read {missing_reads}"
    );

    let canonical = orbit_core::test_support::canonical_bundle_reads();
    let updated = orbit_core::adapter::command::execute_tool_command(
        &runtime,
        "orbit.task.update",
        json!({"id": task.id, "title": "Renamed once"}),
        None,
        None,
    )
    .expect("title update");
    assert_eq!(updated["title"], "Renamed once");
    let update_reads = orbit_core::test_support::canonical_bundle_reads() - canonical;
    assert!(
        update_reads <= 2,
        "a field-only update reads at most two bundles, read {update_reads}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &task.id).unwrap().title,
        "Renamed once",
        "the bounded update still persists the title"
    );
}

fn tool_status_notes_use_shared_validation() {
    use serde_json::json;
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = orbit_core::composition::from_roots(
        &root.path().join("global"),
        &root.path().join("repo/.orbit"),
    )
    .unwrap();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Note validation".into(),
            ..Default::default()
        },
    )
    .unwrap();
    let token = format!("ghp_{}", "a".repeat(36));
    orbit_core::adapter::command::execute_tool_command(
        &runtime,
        "orbit.task.update",
        json!({"id":task.id,"status":"blocked","note":format!("GITHUB_TOKEN={token}")}),
        None,
        None,
    )
    .unwrap();
    assert!(
        task::get_task_history(runtime.stored(), &task.id)
            .unwrap()
            .iter()
            .any(|event| event.note.as_deref() == Some("GITHUB_TOKEN=[REDACTED_SECRET]"))
    );
    for input in [
        json!({"id":task.id,"note":"orphan"}),
        json!({"id":task.id,"status":"blocked","note":"orphan"}),
    ] {
        let error = orbit_core::adapter::command::execute_tool_command(
            &runtime,
            "orbit.task.update",
            input,
            None,
            None,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains(
                "`note` requires a status change; use `comment` for free-form discussion"
            ),
            "{error}"
        );
    }
}

/// The tool's `status: "backlog"` on a proposal is recorded as its approval
/// by the shared update, with the pilot's blockers, and stays narrower than
/// an operator's: no field edit, no force, no resident record.
fn tool_status_write_to_backlog_records_the_proposal_approval() {
    use orbit_core::test_support::fixture_engine::{RunLifecycle, TaskAutomationUpdate};
    use orbit_types::task::{DecisionAnswer, DecisionBinding, DecisionGate, DecisionRequest};
    use serde_json::{Value, json};

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = orbit_core::composition::from_roots(
        &root.path().join("global"),
        &root.path().join("repo/.orbit"),
    )
    .unwrap();
    let blocker = "Await operator credentials before executing the repair";
    let blocker_warning = format!("Task-pilot blocker: {blocker}");
    let add = |status: TaskStatus, blocked: bool| {
        let id = task::add_task(
            &runtime,
            TaskAddParams {
                title: "Status write".into(),
                plan: "Do it.".into(),
                complexity: TaskComplexity::Low,
                status: Some(status),
                ..Default::default()
            },
        )
        .unwrap()
        .id;
        if blocked {
            task::update_task_as_human(
                &runtime,
                &id,
                TaskUpdateParams {
                    comment: Some(format!(
                        "operation_id={}\n{}",
                        "a".repeat(64),
                        json!({"assessment": {"blocked_by": [blocker]}})
                    )),
                    ..Default::default()
                },
                "task-pilot".to_string(),
            )
            .unwrap();
        }
        id
    };
    let write = |input: Value| {
        orbit_core::adapter::command::execute_tool_command(
            &runtime,
            "orbit.task.update",
            input,
            None,
            Some("claude-sonnet-5-6".to_string()),
        )
    };
    let warnings = |output: &Value| -> Vec<String> {
        output["warnings"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|warning| warning.as_str().unwrap().to_string())
            .collect()
    };
    let last_status_entry = |id: &str| {
        task::get_task_history(runtime.stored(), id)
            .unwrap()
            .into_iter()
            .rfind(|entry| entry.to_status.is_some() && entry.from_status != entry.to_status)
            .unwrap()
    };

    let id = add(TaskStatus::Proposed, true);
    for extra in [
        json!({"title": "Edited on approval"}),
        json!({"force": true}),
        json!({"comment": r#"{"kind":"resident.answer"}"#}),
    ] {
        let mut input = json!({"id": id, "status": "backlog"});
        input
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        write(input).expect_err("the tool approval is narrow");
    }
    let approved = write(json!({
        "id": id, "status": "backlog", "note": "Ship it", "comment": "Approving"
    }))
    .unwrap();
    assert_eq!(approved["status"], "backlog", "{approved}");
    let found = warnings(&approved);
    // The blocker, and the empty footprint once.
    assert_eq!(found.len(), 2, "{approved}");
    assert_eq!(found[0], blocker_warning, "{approved}");
    let entry = last_status_entry(&id);
    assert_eq!(entry.event, "proposal_approved");
    assert_eq!(entry.note.as_deref(), Some("Ship it"));
    let comments = task::get_task_comments(runtime.stored(), &id).unwrap();
    assert_eq!(
        comments.last().unwrap().by,
        "claude",
        "the approval comment keeps its agent-family author"
    );

    let clean = add(TaskStatus::Proposed, false);
    let approved = write(json!({"id": clean, "status": "backlog"})).unwrap();
    assert_eq!(warnings(&approved).len(), 1, "{approved}");
    assert_eq!(last_status_entry(&clean).event, "proposal_approved");

    // An open decision is the Approve control's refusal, not the status write's.
    let decided = add(TaskStatus::Proposed, false);
    let answer = |id: &str| DecisionAnswer {
        id: id.into(),
        label: id.into(),
        consequence: id.into(),
        option: None,
        risk_tier: Default::default(),
        acts: Vec::new(),
    };
    let request = DecisionRequest::new(
        decided.clone(),
        DecisionGate::AgentRequest,
        vec![answer("approve"), answer("reject")],
        DecisionBinding::for_task(&task::get_task(runtime.stored(), &decided).unwrap(), None),
        "agent_request".into(),
        chrono::Utc::now(),
    );
    orbit_core::test_support::EngineHost::new(&runtime)
        .apply_task_automation_update(
            &decided,
            TaskAutomationUpdate {
                append_history: vec![request.history_entry("system")],
                ..Default::default()
            },
        )
        .unwrap();
    write(json!({"id": decided, "status": "backlog"})).unwrap();
    assert_eq!(last_status_entry(&decided).event, "proposal_approved");

    for from in [TaskStatus::Blocked, TaskStatus::Someday] {
        let id = add(from, true);
        let moved = write(json!({"id": id, "status": "backlog"})).unwrap();
        assert!(
            !warnings(&moved).contains(&blocker_warning),
            "{from}: {moved}"
        );
        assert_eq!(last_status_entry(&id).event, "status_changed", "{from}");
    }

    // The tool's move into progress stays the start body.
    let started = add(TaskStatus::Backlog, false);
    write(json!({"id": started, "status": "in-progress"})).unwrap();
    assert_eq!(last_status_entry(&started).event, "started");
}

fn mcp_start_rejects_lands_nothing_before_approval_or_history_changes() {
    use orbit_core::adapter::command::ToolEntryPoint;
    use orbit_types::tool::{McpCapability, ToolSessionContext};
    use serde_json::json;

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Proposed task start".into(),
            plan: "Implement the proposed task.".into(),
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap();
    let before = task::get_task(runtime.stored(), &task.id).unwrap();
    let history = task::get_task_history(runtime.stored(), &task.id).unwrap();
    let comments = task::get_task_comments(runtime.stored(), &task.id).unwrap();
    let session = ToolSessionContext {
        effective_capabilities: [McpCapability::Agent].into_iter().collect(),
        ..Default::default()
    };

    let refusal = orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        &runtime,
        "orbit.task.update",
        json!({
            "id": task.id,
            "status": "in-progress",
            "lands_nothing": "Work was superseded",
        }),
        None,
        None,
        ToolEntryPoint::Mcp,
        session,
    )
    .expect_err("a start must not accept a review-close landing waiver");
    assert!(
        refusal.to_string().contains("`lands_nothing`")
            && refusal
                .to_string()
                .contains("closing a task in review as done"),
        "the refusal must name the field and its valid use: {refusal}"
    );
    assert_eq!(task::get_task(runtime.stored(), &task.id).unwrap(), before);
    assert_eq!(
        task::get_task_history(runtime.stored(), &task.id).unwrap(),
        history,
        "the proposed task must not be approved or started"
    );
    assert_eq!(
        task::get_task_comments(runtime.stored(), &task.id).unwrap(),
        comments
    );
}

fn run_owned_status_refusal_adapts_recovery_by_caller_class() {
    use chrono::Utc;
    use orbit_common::ForceOverridableKind;
    use orbit_core::adapter::command::ToolEntryPoint;
    use orbit_core::app::task::{TaskUpdateAuthority, TaskWriteScreen};
    use orbit_core::runtime::context::ActorIdentity;
    use orbit_core::test_support::fixture_engine::RunLifecycle;
    use orbit_types::tool::{McpTransport, ToolSessionContext};
    use orbit_types::workflow::JobRunState;
    use serde_json::json;

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::runtime::with_actor(
        orbit_core::composition::from_roots(&global, &workspace).unwrap(),
        ActorIdentity::human("human:operator"),
    );

    let proposed = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Run-owned proposed task".into(),
            plan: "Wait for owning run.".into(),
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap();
    let backlog = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Run-owned backlog task".into(),
            plan: "Wait for owning run.".into(),
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();

    let run = RunLifecycle::insert_job_run(
        &orbit_core::test_support::EngineHost::new(&runtime),
        "local-run-ownership-fixture",
        1,
        Utc::now(),
        Some(json!({ "task_ids": [proposed.id, backlog.id] })),
        None,
    )
    .unwrap();
    RunLifecycle::mark_job_run_running(
        &orbit_core::test_support::EngineHost::new(&runtime),
        &run.run_id,
        Utc::now(),
        std::process::id(),
    )
    .unwrap();

    let assert_refusal = |error: OrbitError, expect_force: bool, context: &str| {
        let refusal = error
            .force_overridable()
            .unwrap_or_else(|| panic!("{context}: expected ForceOverridable, got {error}"));
        assert_eq!(
            refusal.kind,
            ForceOverridableKind::RunStillOwnsTask,
            "{context}"
        );
        assert_eq!(
            refusal.run_id.as_deref(),
            Some(run.run_id.as_str()),
            "{context}"
        );
        let message = error.to_string();
        assert!(message.contains(&run.run_id), "{context}: {message}");
        assert!(message.contains("running"), "{context}: {message}");
        if expect_force {
            assert!(
                message.contains("stop the run first or use --force to override"),
                "{context}: expected --force guidance, got: {message}"
            );
        } else {
            assert!(
                !message.contains("--force"),
                "{context}: agent/MCP refusal must not mention --force: {message}"
            );
            assert!(
                message.contains("wait for the run to finish or ask the operator to stop it"),
                "{context}: expected agent/MCP recovery guidance, got: {message}"
            );
        }
    };

    // 1. Agent and MCP callers through the public runtime API never see `--force`.
    let agent_tool_error = orbit_core::adapter::command::execute_tool_command(
        &runtime,
        "orbit.task.update",
        json!({ "id": backlog.id, "status": "someday", "model": "claude" }),
        None,
        Some("claude".into()),
    )
    .expect_err("agent tool status change must be refused");
    assert_refusal(agent_tool_error, false, "agent orbit.task.update someday");

    // MCP caller with no model/agent on a human host (e.g. stdio / ssh-mcp)
    // reaches every orbit.task.update branch without `--force`.
    let mcp_session = || ToolSessionContext {
        origin_session_id: Some("mcp-session-1".into()),
        transport: Some(McpTransport::SshMcp),
        ..Default::default()
    };
    let mcp_proposed_to_backlog =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            &runtime,
            "orbit.task.update",
            json!({ "id": proposed.id, "status": "backlog" }),
            None,
            None,
            ToolEntryPoint::Mcp,
            mcp_session(),
        )
        .expect_err("MCP proposed->backlog must be refused");
    assert_refusal(mcp_proposed_to_backlog, false, "mcp proposed->backlog");

    let mcp_start =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            &runtime,
            "orbit.task.update",
            json!({ "id": backlog.id, "status": "in-progress" }),
            None,
            None,
            ToolEntryPoint::Mcp,
            mcp_session(),
        )
        .expect_err("MCP ->in-progress must be refused");
    assert_refusal(mcp_start, false, "mcp ->in-progress");

    let mcp_someday =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            &runtime,
            "orbit.task.update",
            json!({ "id": backlog.id, "status": "someday" }),
            None,
            None,
            ToolEntryPoint::Mcp,
            mcp_session(),
        )
        .expect_err("MCP ->someday must be refused");
    assert_refusal(mcp_someday, false, "mcp ->someday");

    let agent_identity_error = task::update_task_with_identity(
        &runtime,
        &backlog.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Someday),
            ..Default::default()
        },
        None,
        Some("codex".into()),
    )
    .expect_err("attributed agent runtime update must be refused");
    assert_refusal(
        agent_identity_error,
        false,
        "update_task_with_identity agent",
    );

    let agent_actor_error = task::update_task_with_identity(
        &orbit_core::runtime::with_actor(runtime.clone(), ActorIdentity::agent("codex")),
        &backlog.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Someday),
            ..Default::default()
        },
        None,
        None,
    )
    .expect_err("agent actor runtime update must be refused");
    assert_refusal(
        agent_actor_error,
        false,
        "agent actor update_task_with_identity",
    );

    // 2. Human operator surface keeps naming `--force`.
    let human_update_error = task::update_task_screened(
        &runtime,
        &backlog.id,
        TaskUpdateParams {
            status: Some(TaskStatus::Someday),
            ..Default::default()
        },
        &TaskWriteScreen::unbound(false),
        TaskUpdateAuthority::Lifecycle,
        None,
        None,
    )
    .expect_err("human update_task_screened must be refused");
    assert_refusal(human_update_error, true, "human update_task_screened");

    let human_approve_error =
        task::approve_task_screened(&runtime, &proposed.id, None, None, None, Default::default())
            .expect_err("human approve_task_screened must be refused");
    assert_refusal(human_approve_error, true, "human approve_task_screened");

    // 3. Refused status changes leave both tasks and the owning run unchanged.
    assert_eq!(
        task::get_task(runtime.stored(), &proposed.id)
            .unwrap()
            .status,
        TaskStatus::Proposed
    );
    assert_eq!(
        task::get_task(runtime.stored(), &backlog.id)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );
    assert_eq!(
        orbit_core::app::run::show_job_run(&runtime, &run.run_id)
            .unwrap()
            .state,
        JobRunState::Running
    );
}

fn guarded_lifecycle_update_waits_for_live_writer_and_keeps_missing_not_found() {
    use orbit_common::NotFoundKind;
    use orbit_core::test_support::fixture_store::test_support::pause_next_pending_write_finish;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;
    use tracing_subscriber::layer::{Context, Layer};
    use tracing_subscriber::prelude::*;

    struct EnvelopeReadEnterLayer {
        armed: AtomicBool,
        entered: Mutex<Option<mpsc::SyncSender<()>>>,
    }

    impl<S> Layer<S> for EnvelopeReadEnterLayer
    where
        S: tracing::Subscriber + for<'lookup> tracing_subscriber::registry::LookupSpan<'lookup>,
    {
        fn on_enter(&self, span_id: &tracing::span::Id, ctx: Context<'_, S>) {
            let Some(span) = ctx.span(span_id) else {
                return;
            };
            if span.name() == "task_envelope_canonical_read"
                && self.armed.swap(false, Ordering::SeqCst)
                && let Some(sender) = self.entered.lock().expect("entered sender lock").take()
            {
                let _ = sender.send(());
            }
        }
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let workspace_id = runtime.base().workspace_id().unwrap();
    let bundle_dir = |task_id: &str| {
        global
            .join("tasks/workspaces")
            .join(&workspace_id)
            .join(task_id)
    };
    let timeout = Duration::from_secs(10);

    let run_while_writer_paused = |task_id: &str, writer_input: Value, updater_input: Value| {
        let (paused_tx, paused_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (done_tx, done_rx) = mpsc::sync_channel(1);
        let dir = bundle_dir(task_id);
        let dispatch = Arc::new(tracing_subscriber::Registry::default().with(
            EnvelopeReadEnterLayer {
                armed: AtomicBool::new(true),
                entered: Mutex::new(Some(entered_tx)),
            },
        ));
        std::thread::scope(|scope| {
            let runtime_ref = &runtime;
            let dir_ref = &dir;
            let writer = scope.spawn(move || {
                pause_next_pending_write_finish(dir_ref.clone(), move || {
                    paused_tx
                        .send(())
                        .expect("signal post-rename pre-finish window");
                    release_rx
                        .recv_timeout(timeout)
                        .expect("release pending.finish()");
                });
                orbit_core::adapter::command::execute_tool_command(
                    runtime_ref,
                    "orbit.task.update",
                    writer_input,
                    None,
                    None,
                )
                .expect("writer update succeeds");
            });

            paused_rx
                .recv_timeout(timeout)
                .expect("writer reached window after rewrite_envelope");
            assert!(
                dir.join(".pending-write.yaml").is_file(),
                ".pending-write.yaml must exist before pending.finish()"
            );

            let updater_dispatch = Arc::clone(&dispatch);
            let updater = scope.spawn(move || {
                let result = tracing::subscriber::with_default(updater_dispatch, || {
                    orbit_core::adapter::command::execute_tool_command(
                        runtime_ref,
                        "orbit.task.update",
                        updater_input,
                        None,
                        None,
                    )
                });
                done_tx.send(result).expect("send updater result");
            });

            entered_rx
                .recv_timeout(timeout)
                .expect("guarded update entered envelope read");
            assert!(
                matches!(done_rx.try_recv(), Err(mpsc::TryRecvError::Empty)),
                "guarded update must wait on the live writer rather than failing early"
            );

            release_tx.send(()).expect("allow pending.finish()");
            writer.join().expect("join writer");
            updater.join().expect("join updater");
        });
        done_rx.recv_timeout(timeout).expect("updater result")
    };

    let proposed_comment = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Comment while approving".into(),
            plan: "Approve after comment writer settles.".into(),
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap();
    let proposed_transition = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Transition while updating".into(),
            plan: "Start after writer settles.".into(),
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap();
    let timeout_task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Contention timeout".into(),
            plan: "Timeout reports typed contention.".into(),
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Proposed),
            ..Default::default()
        },
    )
    .unwrap();

    // 1. Live comment writer paused after `rewrite_envelope`: guarded
    // `status: "backlog"` waits for settlement and approves the task instead of
    // reporting `NotFound`.
    let updated = run_while_writer_paused(
        &proposed_comment.id,
        json!({"id": proposed_comment.id, "comment": "Concurrent comment"}),
        json!({"id": proposed_comment.id, "status": "backlog"}),
    )
    .expect("guarded backlog update succeeds after writer settles");
    assert_eq!(updated["status"], "backlog");
    assert_eq!(
        task::get_task(runtime.stored(), &proposed_comment.id)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );
    assert!(
        task::get_task_comments(runtime.stored(), &proposed_comment.id)
            .unwrap()
            .iter()
            .any(|comment| comment.message == "Concurrent comment")
    );

    // 2. Live writer transitions `Proposed -> Backlog`: a concurrent
    // `status: "backlog"` + `title` update observes the settled `Backlog`
    // status (permitting the field edit without approval rejection or
    // `NotFound`), then a concurrent comment writer during `status: "in-progress"`
    // also settles cleanly.
    let updated = run_while_writer_paused(
        &proposed_transition.id,
        json!({"id": proposed_transition.id, "status": "backlog"}),
        json!({
            "id": proposed_transition.id,
            "status": "backlog",
            "title": "Settled backlog title"
        }),
    )
    .expect("settled backlog update allows title edit");
    assert_eq!(updated["status"], "backlog");
    assert_eq!(updated["title"], "Settled backlog title");

    let started = run_while_writer_paused(
        &proposed_transition.id,
        json!({"id": proposed_transition.id, "comment": "Comment before start"}),
        json!({"id": proposed_transition.id, "status": "in-progress"}),
    )
    .expect("guarded in-progress update succeeds after writer settles");
    assert_eq!(started["status"], "in-progress");
    assert_eq!(
        task::get_task(runtime.stored(), &proposed_transition.id)
            .unwrap()
            .status,
        TaskStatus::InProgress
    );

    // 3. When a live writer holds past the lock deadline, guarded updates
    // report typed `FileLockTimeout` contention rather than `NotFound`.
    {
        let (paused_tx, paused_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let dir = bundle_dir(&timeout_task.id);
        std::thread::scope(|scope| {
            let runtime_ref = &runtime;
            let task_id = timeout_task.id.as_str();
            let dir_ref = &dir;
            let writer = scope.spawn(move || {
                pause_next_pending_write_finish(dir_ref.clone(), move || {
                    paused_tx
                        .send(())
                        .expect("signal post-rename pre-finish window");
                    release_rx
                        .recv_timeout(timeout)
                        .expect("release pending.finish()");
                });
                orbit_core::adapter::command::execute_tool_command(
                    runtime_ref,
                    "orbit.task.update",
                    json!({"id": task_id, "comment": "Held writer"}),
                    None,
                    None,
                )
                .expect("comment write succeeds");
            });

            paused_rx
                .recv_timeout(timeout)
                .expect("writer reached window after rewrite_envelope");

            for target in ["backlog", "in-progress"] {
                let error = orbit_core::test_support::with_task_commit_lock_timeout(
                    Duration::from_millis(120),
                    || {
                        orbit_core::adapter::command::execute_tool_command(
                            runtime_ref,
                            "orbit.task.update",
                            json!({"id": task_id, "status": target}),
                            None,
                            None,
                        )
                    },
                )
                .expect_err("held writer past lock deadline must return contention");
                assert!(
                    matches!(error, OrbitError::FileLockTimeout(_)),
                    "guarded {target} update must report FileLockTimeout contention, got {error:?}"
                );
            }

            release_tx.send(()).expect("allow pending.finish()");
            writer.join().expect("join writer");
        });
    }

    // 4. A genuinely absent task keeps its not-found outcome.
    for target in ["backlog", "in-progress"] {
        let error = orbit_core::adapter::command::execute_tool_command(
            &runtime,
            "orbit.task.update",
            json!({"id": "ORB-99999", "status": target}),
            None,
            None,
        )
        .expect_err("absent task must remain not-found");
        assert!(
            matches!(
                error,
                OrbitError::NotFound {
                    kind: NotFoundKind::Task,
                    ..
                }
            ),
            "absent task for {target} must return NotFound, got {error:?}"
        );
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    claim_refused_start_leaves_document_status_history_and_artifacts_unchanged_scenarios,
    claim_refused_start_leaves_document_status_history_and_artifacts_unchanged
);

crate::scenario_table!(
    activity_updates_refuse_replica_writes_and_preserve_owner_updates_scenarios,
    activity_updates_refuse_replica_writes_and_preserve_owner_updates,
    guarded_start_and_activity_notes_redact_before_persistence,
    tool_status_notes_use_shared_validation,
    tool_status_write_to_backlog_records_the_proposal_approval,
    rejected_artifacts_leave_status_document_and_history_unchanged,
    automation_persists_returned_summary_crew_and_run_history_without_status_change,
    pr_status_updates_share_admission_and_trim_before_storage,
    muse_identity_is_accepted_and_mismatches_refused,
    tag_changes_record_previous_and_new_tags_in_history,
    delete_outside_proposed_or_rejected_carries_the_force_overridable_code,
    run_owned_status_refusal_adapts_recovery_by_caller_class,
    guarded_lifecycle_update_waits_for_live_writer_and_keeps_missing_not_found
);

crate::scenario_table!(
    mcp_start_landing_waiver_scenarios,
    mcp_start_rejects_lands_nothing_before_approval_or_history_changes
);

crate::scenario_table!(
    show_and_title_update_bound_bundle_reads_scenarios,
    show_and_title_update_bound_bundle_reads
);

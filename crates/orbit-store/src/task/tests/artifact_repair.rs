//! Security regression tests for `TaskV2Store::repair_artifact_blobs`:
//! crash recovery between manifest commit and repair history emission,
//! under-lock manifest identity drift refusal, and Unix descriptor-pinned
//! atomic `linkat` publication against concurrent leaf/ancestor substitution.

use chrono::{Duration, Utc};
use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_types::task::{
    ArtifactManifestV2, ArtifactPayloadLoss, TASK_ARTIFACT_SCHEMA_VERSION, TASK_ARTIFACTS_DIR_NAME,
    TASK_ENVELOPE_FILE_NAME, TASK_EVENTS_FILE_NAME, TaskArtifact, TaskEnvelopeV2, TaskEventRowV2,
    TaskHistoryEntry, TaskPriority, TaskStatus, TaskType,
};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::{TempDir, tempdir};

use crate::Store;
use crate::boundary::TaskCommitBoundary;
use crate::contract::{
    ArtifactBlobRepairRequest, TaskArtifactUpdateParams, TaskCreateParams, TaskHistoryUpdateParams,
};
use crate::driver::file::task_bundle::artifact_blob::{
    BlobReadError, blob_read_fault_hook, has_contained_bundle_artifact_file, journal_publish_hook,
    read_contained_artifact_blob, read_contained_bundle_artifact_file,
    remove_contained_bundle_artifact_file, restored_blob_publish_hook,
    write_contained_bundle_artifact_file_no_replace, write_contained_restored_artifact_blob,
};
use crate::driver::file::task_bundle::read_events_at;
use crate::repository::task_bundle::next_event_id;
use crate::repository::task_index::{BindWorkspaceParams, TaskRegistryStore, task_registry_path};
use crate::task::TaskV2Store;
use crate::task::artifact_repair::{fault_hook, has_pending_repair_journal};

fn test_store(temp: &TempDir) -> TaskV2Store {
    let registry =
        TaskRegistryStore::open(&task_registry_path(temp.path())).expect("open registry");
    let repo_dir = temp.path().join("repo");
    let orbit_dir = repo_dir.join(".orbit");
    fs::create_dir_all(&orbit_dir).expect("create orbit dir");
    let binding = registry
        .bind_workspace(BindWorkspaceParams {
            partition_id: Some("ws_repair_test".to_string()),
            slug: "Orbit Repair Test".to_string(),
            repo_root: repo_dir.clone(),
            workspace_path: repo_dir,
            orbit_dir,
            repo_fingerprint: None,
        })
        .expect("bind workspace");
    let host = Store::open(&temp.path().join("orbit.db")).expect("open store");
    let boundary = Arc::new(
        TaskCommitBoundary::new(host, registry.clone(), binding.partition_id.clone())
            .expect("open commit boundary"),
    );
    TaskV2Store::with_commit_boundary(registry, binding.partition_id, boundary)
}

fn create_task_with_artifact(
    store: &TaskV2Store,
    artifact_path: &str,
    bytes: &[u8],
) -> (String, PathBuf, PathBuf) {
    let params = TaskCreateParams {
        actor: "human:tester".to_string(),
        parent_id: None,
        title: "Repair fault test".to_string(),
        description: "Fixture".to_string(),
        acceptance_criteria: Vec::new(),
        dependencies: Vec::new(),
        relations: Vec::new(),
        tags: vec!["no-diff-expected".to_string()],
        hold: None,
        required_tools: Vec::new(),
        granted_tools: Vec::new(),
        requires_labels: Vec::new(),
        not_before: None,
        plan: String::new(),
        execution_summary: String::new(),
        context_files: Vec::new(),
        repo_root: None,
        created_by: Some("human:tester".to_string()),
        created_by_model: None,
        planned_by: None,
        implemented_by: None,
        status: TaskStatus::Backlog,
        priority: TaskPriority::Medium,
        complexity: None,
        task_type: TaskType::Chore,
        external_refs: Vec::new(),
        source_task_id: None,
        crew: None,
        crew_source: None,
        orchestrator: None,
        orchestrator_model: None,
        orchestrator_model_source: None,
        origin: None,
        rule_fingerprint: None,
        comments: Vec::new(),
        context_creation: Vec::new(),
        creation_decision: None,
        write_provenance: None,
        initial_artifacts: vec![TaskArtifact {
            path: artifact_path.into(),
            media_type: "text/plain".into(),
            content: bytes.to_vec(),
            created_by: Some("human:tester".into()),
        }],
    };
    let created = store.create_task(params).expect("create task");
    let bundle_dir = store.bundle_store.bundle_path(&created.id).expect("bundle");
    let manifest = store
        .get_task_artifact_manifest(&created.id)
        .expect("manifest")
        .expect("files");
    let blob_path = bundle_dir
        .join(TASK_ARTIFACTS_DIR_NAME)
        .join(&manifest[0].blob);
    (created.id, bundle_dir, blob_path)
}

#[test]
fn crash_between_manifest_commit_and_history_event_recovers_audit_event_on_retry() {
    let temp = TempDir::new().expect("tempdir");
    let store = test_store(&temp);
    let bytes = b"crash-recovery-blob-bytes\n";
    let (task_id, bundle_dir, blob_path) =
        create_task_with_artifact(&store, "logs/crash.log", bytes);
    fs::remove_file(&blob_path).expect("remove blob");

    let source_file = temp.path().join("crash-source.log");
    fs::write(&source_file, bytes).expect("write source");

    let request = ArtifactBlobRepairRequest {
        task_ids: vec![task_id.clone()],
        source_paths: vec![source_file],
        acknowledge_loss: false,
        reason: None,
        actor: "human:tester".into(),
        write_provenance: None,
        confirm: true,
    };

    // Inject a crash right after manifest/blob commit and before events.jsonl append.
    fault_hook::arm_after_manifest_fault(Some(task_id.clone()));
    let err = store
        .repair_artifact_blobs(&request)
        .expect_err("injected crash must return error");
    fault_hook::clear_after_manifest_fault();
    assert!(
        err.to_string().contains("injected crash"),
        "unexpected error: {err}"
    );

    // Blob is restored on disk, journal remains, and history event is not yet present.
    assert_eq!(fs::read(&blob_path).expect("restored blob"), bytes);
    assert!(has_pending_repair_journal(&bundle_dir).expect("journal exists"));
    let events_mid = read_events_at(&bundle_dir)
        .expect("events")
        .expect("settled");
    assert!(
        events_mid
            .iter()
            .all(|ev| ev.event_type != "artifact_blobs_repaired"),
        "event must not yet be written before recovery"
    );

    // Retrying repair settles the journal and records the audit history event once.
    let retry_report = store
        .repair_artifact_blobs(&request)
        .expect("retry must recover journal cleanly");
    assert!(!retry_report.dry_run);
    assert!(!has_pending_repair_journal(&bundle_dir).expect("journal cleared"));
    let events_after = read_events_at(&bundle_dir)
        .expect("events")
        .expect("settled");
    let repair_events: Vec<_> = events_after
        .iter()
        .filter(|ev| ev.event_type == "artifact_blobs_repaired")
        .collect();
    assert_eq!(
        repair_events.len(),
        1,
        "exactly one repair audit event must be settled"
    );
    assert!(
        repair_events[0]
            .note
            .as_deref()
            .is_some_and(|note| note.contains("logs/crash.log")),
        "repair note must name restored path: {:?}",
        repair_events[0].note
    );

    // Re-running again is idempotent and appends no duplicate event.
    store
        .repair_artifact_blobs(&request)
        .expect("second retry succeeds");
    let events_final = read_events_at(&bundle_dir)
        .expect("events")
        .expect("settled");
    assert_eq!(
        events_final
            .iter()
            .filter(|ev| ev.event_type == "artifact_blobs_repaired")
            .count(),
        1
    );
}

#[test]
fn concurrent_manifest_identity_drift_between_scan_and_lock_is_refused() {
    let temp = TempDir::new().expect("tempdir");
    let store = test_store(&temp);
    let bytes = b"initial-missing-log\n";
    let (task_id, bundle_dir, blob_path) =
        create_task_with_artifact(&store, "logs/drift.log", bytes);
    fs::remove_file(&blob_path).expect("remove blob");

    let manifest_path = bundle_dir
        .join(TASK_ARTIFACTS_DIR_NAME)
        .join("manifest.yaml");
    let manifest_for_hook = manifest_path.clone();
    fault_hook::set_before_task_lock(move |_| {
        let raw = fs::read_to_string(&manifest_for_hook).expect("read manifest");
        let mut manifest: ArtifactManifestV2 = serde_yaml::from_str(&raw).expect("parse manifest");
        manifest.files[0].sha256 = sha256_hex(b"concurrently-updated-content\n");
        manifest.files[0].size_bytes = b"concurrently-updated-content\n".len() as u64;
        fs::write(
            &manifest_for_hook,
            serde_yaml::to_string(&manifest).expect("yaml"),
        )
        .expect("rewrite manifest");
    });

    let request = ArtifactBlobRepairRequest {
        task_ids: vec![task_id.clone()],
        source_paths: vec![],
        acknowledge_loss: true,
        reason: Some("stale scan should fail closed".into()),
        actor: "human:tester".into(),
        write_provenance: None,
        confirm: true,
    };
    let err = store
        .repair_artifact_blobs(&request)
        .expect_err("concurrent manifest digest/size drift must be refused");
    assert!(
        err.to_string().contains("changed concurrently"),
        "unexpected error: {err}"
    );
    let manifest_after = store
        .get_task_artifact_manifest(&task_id)
        .expect("manifest")
        .expect("files");
    assert!(
        manifest_after[0].payload_loss.is_none(),
        "changed entry must never be acknowledged lost by a stale scan"
    );
}

#[cfg(unix)]
#[test]
fn racy_leaf_overwrite_and_ancestor_substitution_cannot_clobber_or_escape() {
    use std::os::unix::fs::symlink;

    let temp = tempdir().expect("tempdir");
    let artifacts_root = temp.path().join("artifacts");
    let files_dir = artifacts_root.join("files");
    fs::create_dir_all(&files_dir).expect("create files dir");

    // 1. Concurrent regular file appearing right before `linkat` is NEVER overwritten.
    let blob_rel = "files/.blob-race-regular";
    let dest_path = artifacts_root.join(blob_rel);
    let dest_for_hook = dest_path.clone();
    restored_blob_publish_hook::set(move || {
        fs::write(&dest_for_hook, b"pre-existing-victim").expect("race regular file");
    });
    let err = write_contained_restored_artifact_blob(&artifacts_root, blob_rel, b"restored")
        .expect_err("linkat must refuse overwriting an existing regular file");
    restored_blob_publish_hook::clear();
    assert!(
        OrbitError::from(err)
            .to_string()
            .contains("refusing to overwrite existing artifact blob")
    );
    assert_eq!(
        fs::read(&dest_path).expect("victim intact"),
        b"pre-existing-victim"
    );

    // 2. Concurrent symlink appearing right before `linkat` is refused as OutsideRoot.
    let blob_sym = "files/.blob-race-symlink";
    let sym_dest = artifacts_root.join(blob_sym);
    let outside_victim = temp.path().join("outside-victim.txt");
    let sym_for_hook = sym_dest.clone();
    let victim_for_hook = outside_victim.clone();
    restored_blob_publish_hook::set(move || {
        symlink(&victim_for_hook, &sym_for_hook).expect("race symlink");
    });
    let err = write_contained_restored_artifact_blob(&artifacts_root, blob_sym, b"restored")
        .expect_err("linkat must refuse symlink appearing before publish");
    restored_blob_publish_hook::clear();
    assert!(matches!(err, BlobReadError::OutsideRoot(_)));
    assert!(
        !outside_victim.exists(),
        "outside symlink target must never be created"
    );

    // 3. Concurrent ancestor substitution (`artifacts/files` swapped to a symlink to outside)
    // after `dir_fd` is pinned cannot redirect publication to the outside directory.
    let blob_anc = "files/.blob-race-ancestor";
    let outside_dir = temp.path().join("outside-dir");
    fs::create_dir_all(&outside_dir).expect("create outside dir");
    let moved_files = temp.path().join("moved-original-files");
    let files_for_hook = files_dir.clone();
    let moved_for_hook = moved_files.clone();
    let outside_for_hook = outside_dir.clone();
    restored_blob_publish_hook::set(move || {
        fs::rename(&files_for_hook, &moved_for_hook).expect("move original files dir");
        symlink(&outside_for_hook, &files_for_hook).expect("swap files with outside symlink");
    });
    write_contained_restored_artifact_blob(&artifacts_root, blob_anc, b"pinned-bytes")
        .expect("pinned dir_fd publishes inside original physical directory");
    restored_blob_publish_hook::clear();
    assert!(
        !outside_dir.join(".blob-race-ancestor").exists(),
        "ancestor swap must NEVER redirect write into outside symlink target"
    );
    assert_eq!(
        fs::read(moved_files.join(".blob-race-ancestor")).expect("in original physical dir"),
        b"pinned-bytes"
    );
}

#[test]
fn interrupted_repair_with_intervening_ordinary_event_preserves_audit_and_monotonic_updated_at() {
    let temp = TempDir::new().expect("tempdir");
    let store = test_store(&temp);

    // Part 1: Fenced ordinary task mutation settles the pending journal first
    // before appending its own event (no collision, no lost audit).
    let bytes_a = b"fenced-ordinary-write-blob\n";
    let (task_a, bundle_a, blob_a) = create_task_with_artifact(&store, "logs/fenced.log", bytes_a);
    fs::remove_file(&blob_a).expect("remove blob");
    let source_a = temp.path().join("fenced-source.log");
    fs::write(&source_a, bytes_a).expect("write source");
    let request_a = ArtifactBlobRepairRequest {
        task_ids: vec![task_a.clone()],
        source_paths: vec![source_a],
        acknowledge_loss: false,
        reason: None,
        actor: "human:tester".into(),
        write_provenance: None,
        confirm: true,
    };

    fault_hook::arm_after_manifest_fault(Some(task_a.clone()));
    let _ = store
        .repair_artifact_blobs(&request_a)
        .expect_err("injected crash");
    fault_hook::clear_after_manifest_fault();
    assert!(has_pending_repair_journal(&bundle_a).expect("journal exists"));

    let history_params = TaskHistoryUpdateParams {
        actor: "human:tester".into(),
        status: None,
        status_event: None,
        status_note: None,
        status_decision: None,
        append_history: vec![TaskHistoryEntry {
            at: Utc::now(),
            by: "human:tester".into(),
            event: "updated".into(),
            note: Some("ordinary intervening note".into()),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: None,
            surface: None,
            caller: None,
            actor: None,
        }],
        append_comments: Vec::new(),
        expected_status: None,
        operator_comment: false,
        answers_reopening: false,
        planned_by: None,
        implemented_by: None,
        write_provenance: None,
    };
    store
        .update_task_history(&task_a, &history_params)
        .expect("ordinary task mutation must settle journal and succeed");
    assert!(
        !has_pending_repair_journal(&bundle_a).expect("journal cleared by fence"),
        "ordinary task write must settle pending repair journal before mutating"
    );
    let events_a = read_events_at(&bundle_a).expect("events").expect("settled");
    let repair_pos = events_a
        .iter()
        .position(|ev| ev.event_type == "artifact_blobs_repaired")
        .expect("repair event committed by fence");
    let ordinary_pos = events_a
        .iter()
        .position(|ev| ev.note.as_deref() == Some("ordinary intervening note"))
        .expect("ordinary event committed");
    assert!(
        repair_pos < ordinary_pos,
        "fenced repair settlement must precede the ordinary event"
    );
    assert!(
        events_a[repair_pos].operation_id.is_some(),
        "repair event must record unique operation_id"
    );

    // Retrying repair afterwards is a clean idempotent no-op.
    store
        .repair_artifact_blobs(&request_a)
        .expect("retry after fenced settlement succeeds");
    let events_a_after = read_events_at(&bundle_a).expect("events").expect("settled");
    assert_eq!(
        events_a_after
            .iter()
            .filter(|ev| ev.event_type == "artifact_blobs_repaired")
            .count(),
        1
    );

    // Part 2: Even if an intervening ordinary event already claimed the next
    // sequential EV-(max+1) slot and advanced envelope.updated_at before
    // recovery runs, recovery matches strictly by unique operation_id,
    // allocates a fresh safe event_id, and never regresses updated_at.
    let bytes_b = b"preexisting-ordinary-event-blob\n";
    let (task_b, bundle_b, blob_b) =
        create_task_with_artifact(&store, "logs/collision.log", bytes_b);
    fs::remove_file(&blob_b).expect("remove blob");
    let source_b = temp.path().join("collision-source.log");
    fs::write(&source_b, bytes_b).expect("write source");
    let request_b = ArtifactBlobRepairRequest {
        task_ids: vec![task_b.clone()],
        source_paths: vec![source_b],
        acknowledge_loss: false,
        reason: None,
        actor: "human:tester".into(),
        write_provenance: None,
        confirm: true,
    };

    fault_hook::arm_after_manifest_fault(Some(task_b.clone()));
    let _ = store
        .repair_artifact_blobs(&request_b)
        .expect_err("injected crash");
    fault_hook::clear_after_manifest_fault();
    assert!(has_pending_repair_journal(&bundle_b).expect("journal exists"));

    let existing_events = read_events_at(&bundle_b).expect("events").expect("settled");
    let colliding_id = next_event_id(&existing_events);
    let later_at = Utc::now() + Duration::seconds(120);
    let intervening_row = TaskEventRowV2 {
        actor: None,
        schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
        event_id: colliding_id.clone(),
        at: later_at,
        by: "human:tester".into(),
        event_type: "updated".into(),
        note: Some("pre-existing ordinary event claiming next sequential id".into()),
        from_status: None,
        to_status: None,
        operation_id: None,
        decision: None,
        surface: None,
        caller: None,
    };
    let events_path = bundle_b.join(TASK_EVENTS_FILE_NAME);
    let mut events_raw = fs::read_to_string(&events_path).expect("read events");
    events_raw.push_str(&serde_json::to_string(&intervening_row).expect("json"));
    events_raw.push('\n');
    fs::write(&events_path, events_raw).expect("append intervening event");

    let env_path = bundle_b.join(TASK_ENVELOPE_FILE_NAME);
    let mut envelope: TaskEnvelopeV2 =
        serde_yaml::from_str(&fs::read_to_string(&env_path).expect("read envelope"))
            .expect("parse envelope");
    envelope.updated_at = later_at;
    fs::write(&env_path, serde_yaml::to_string(&envelope).expect("yaml"))
        .expect("advance envelope updated_at");

    store
        .repair_artifact_blobs(&request_b)
        .expect("retry must recover despite sequential event ID collision");
    assert!(!has_pending_repair_journal(&bundle_b).expect("journal cleared"));

    let events_b = read_events_at(&bundle_b).expect("events").expect("settled");
    let repair_events: Vec<_> = events_b
        .iter()
        .filter(|ev| ev.event_type == "artifact_blobs_repaired")
        .collect();
    assert_eq!(
        repair_events.len(),
        1,
        "repair audit event must not be dropped when an ordinary event claimed {colliding_id}"
    );
    assert_ne!(
        repair_events[0].event_id, colliding_id,
        "recovery must allocate a fresh event_id instead of colliding with {colliding_id}"
    );
    assert!(repair_events[0].operation_id.is_some());

    let envelope_after: TaskEnvelopeV2 =
        serde_yaml::from_str(&fs::read_to_string(&env_path).expect("read envelope after"))
            .expect("parse envelope after");
    assert!(
        envelope_after.updated_at >= later_at,
        "recovery must never regress envelope.updated_at ({}) below {}",
        envelope_after.updated_at,
        later_at
    );
}

#[test]
fn interrupted_repair_with_intervening_artifact_replacement_never_misattributes_or_clears_loss() {
    let temp = TempDir::new().expect("tempdir");
    let store = test_store(&temp);

    // Part 1: Fenced `upsert_task_artifacts` settles the pending repair journal
    // first, preserving both the repair audit event and the replacement bytes.
    let v1_bytes = b"fenced-v1-bytes\n";
    let (task_a, bundle_a, blob_a) =
        create_task_with_artifact(&store, "logs/replace.log", v1_bytes);
    fs::remove_file(&blob_a).expect("remove v1 blob");
    let source_a = temp.path().join("v1-source.log");
    fs::write(&source_a, v1_bytes).expect("write source");
    let request_a = ArtifactBlobRepairRequest {
        task_ids: vec![task_a.clone()],
        source_paths: vec![source_a],
        acknowledge_loss: false,
        reason: None,
        actor: "human:tester".into(),
        write_provenance: None,
        confirm: true,
    };

    fault_hook::arm_after_manifest_fault(Some(task_a.clone()));
    let _ = store
        .repair_artifact_blobs(&request_a)
        .expect_err("injected crash");
    fault_hook::clear_after_manifest_fault();
    assert!(has_pending_repair_journal(&bundle_a).expect("journal exists"));

    let v2_bytes = b"fenced-v2-replacement-bytes\n";
    store
        .upsert_task_artifacts(
            &task_a,
            &TaskArtifactUpdateParams {
                origin: None,
                actor: "human:tester".into(),
                owner_run_id: None,
                writer: None,
                upsert_artifacts: vec![TaskArtifact {
                    path: "logs/replace.log".into(),
                    media_type: "text/plain".into(),
                    content: v2_bytes.to_vec(),
                    created_by: Some("human:tester".into()),
                }],
                write_provenance: None,
            },
        )
        .expect("artifact replacement settles pending journal first");
    assert!(!has_pending_repair_journal(&bundle_a).expect("journal cleared"));
    let events_a = read_events_at(&bundle_a).expect("events").expect("settled");
    assert_eq!(
        events_a
            .iter()
            .filter(|ev| ev.event_type == "artifact_blobs_repaired")
            .count(),
        1
    );
    let current = store
        .get_task_artifact(&task_a, "logs/replace.log")
        .expect("read replaced artifact")
        .expect("artifact exists");
    assert_eq!(current.content, v2_bytes);

    // Part 2: Out-of-band manifest replacement before recovery: even if the
    // logical path now points to a completely different (blob, sha256, size)
    // with its own payload_loss marker (or its own valid blob), recovery checks
    // the full planned entry tuple and neither clears the replacement's loss
    // marker nor falsely attributes the replacement to the interrupted repair.
    let orig_bytes = b"original-v1-blob\n";
    let (task_b, bundle_b, blob_b) = create_task_with_artifact(&store, "logs/swap.log", orig_bytes);
    fs::remove_file(&blob_b).expect("remove orig blob");

    // Mark v1 acknowledged-lost first so a restore journal records expected_payload_loss.
    store
        .repair_artifact_blobs(&ArtifactBlobRepairRequest {
            task_ids: vec![task_b.clone()],
            source_paths: vec![],
            acknowledge_loss: true,
            reason: Some("original v1 loss".into()),
            actor: "human:tester".into(),
            write_provenance: None,
            confirm: true,
        })
        .expect("ack v1 loss");

    // Start restoring v1 and crash right after manifest commit.
    let orig_source = temp.path().join("orig-v1.log");
    fs::write(&orig_source, orig_bytes).expect("write v1 source");
    fault_hook::arm_after_manifest_fault(Some(task_b.clone()));
    let _ = store
        .repair_artifact_blobs(&ArtifactBlobRepairRequest {
            task_ids: vec![task_b.clone()],
            source_paths: vec![orig_source],
            acknowledge_loss: false,
            reason: None,
            actor: "human:tester".into(),
            write_provenance: None,
            confirm: true,
        })
        .expect_err("injected crash");
    fault_hook::clear_after_manifest_fault();
    assert!(has_pending_repair_journal(&bundle_b).expect("journal exists"));

    // Simulate an unrelated replacement of `logs/swap.log` in manifest.yaml
    // with a different blob/sha256/size and its own distinct payload_loss.
    let manifest_path = bundle_b.join(TASK_ARTIFACTS_DIR_NAME).join("manifest.yaml");
    let mut manifest: ArtifactManifestV2 =
        serde_yaml::from_str(&fs::read_to_string(&manifest_path).expect("read manifest"))
            .expect("parse manifest");
    let replacement_bytes = b"unrelated-replacement-v2-payload\n";
    let replacement_blob = "files/unrelated-v2.blob";
    fs::write(
        bundle_b
            .join(TASK_ARTIFACTS_DIR_NAME)
            .join(replacement_blob),
        replacement_bytes,
    )
    .expect("write v2 blob");
    let unrelated_loss = ArtifactPayloadLoss {
        acknowledged_at: Utc::now() + Duration::seconds(10),
        acknowledged_by: "human:other".into(),
        reason: "unrelated v2 loss must stay intact".into(),
    };
    manifest.files[0].blob = replacement_blob.into();
    manifest.files[0].sha256 = sha256_hex(replacement_bytes);
    manifest.files[0].size_bytes = replacement_bytes.len() as u64;
    manifest.files[0].payload_loss = Some(unrelated_loss.clone());
    fs::write(
        &manifest_path,
        serde_yaml::to_string(&manifest).expect("yaml"),
    )
    .expect("rewrite manifest with unrelated v2");

    // Run recovery directly via a confirmed no-op repair pass.
    let events_before_recovery = read_events_at(&bundle_b).expect("events").expect("settled");
    let repair_count_before = events_before_recovery
        .iter()
        .filter(|ev| ev.event_type == "artifact_blobs_repaired")
        .count();
    store
        .repair_artifact_blobs(&ArtifactBlobRepairRequest {
            task_ids: vec![task_b.clone()],
            source_paths: vec![],
            acknowledge_loss: false,
            reason: None,
            actor: "human:tester".into(),
            write_provenance: None,
            confirm: true,
        })
        .expect("recovery pass succeeds");
    assert!(!has_pending_repair_journal(&bundle_b).expect("journal cleared"));

    // Unrelated replacement's payload_loss MUST remain untouched and no false
    // repair event may be emitted for it.
    let manifest_after = store
        .get_task_artifact_manifest(&task_b)
        .expect("manifest")
        .expect("files");
    assert_eq!(
        manifest_after[0].payload_loss,
        Some(unrelated_loss),
        "recovery must never clear an unrelated replacement artifact's payload_loss"
    );
    let events_after_recovery = read_events_at(&bundle_b).expect("events").expect("settled");
    let repair_count_after = events_after_recovery
        .iter()
        .filter(|ev| ev.event_type == "artifact_blobs_repaired")
        .count();
    assert_eq!(
        repair_count_after, repair_count_before,
        "recovery must not emit a false repair event attributing an unrelated replacement"
    );
}

#[cfg(unix)]
#[test]
fn journal_descriptor_io_refuses_symlink_ancestors_leaves_and_races() {
    use std::os::unix::fs::symlink;

    let temp = tempdir().expect("tempdir");
    let bundle_dir = temp.path().join("ORB-99999");
    let artifacts_dir = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
    fs::create_dir_all(&artifacts_dir).expect("create artifacts dir");

    let journal_name = ".repair-pending.yaml";

    // 1. Concurrent regular file appearing before `linkat` is never overwritten.
    let journal_path = artifacts_dir.join(journal_name);
    let journal_for_hook = journal_path.clone();
    journal_publish_hook::set(move || {
        fs::write(&journal_for_hook, b"pre-existing-journal").expect("race regular journal");
    });
    let err =
        write_contained_bundle_artifact_file_no_replace(&bundle_dir, journal_name, b"new-journal")
            .expect_err("linkat must refuse overwriting an existing journal file");
    journal_publish_hook::clear();
    assert!(
        OrbitError::from(err)
            .to_string()
            .contains("refusing to overwrite existing artifact file")
    );
    assert_eq!(
        fs::read(&journal_path).expect("existing journal intact"),
        b"pre-existing-journal"
    );
    fs::remove_file(&journal_path).expect("clean regular race file");

    // 2. Concurrent symlink leaf appearing before `linkat` fails closed as
    // OutsideRoot without creating the outside target.
    let outside_target = temp.path().join("outside-journal-victim.yaml");
    let sym_for_hook = journal_path.clone();
    let victim_for_hook = outside_target.clone();
    journal_publish_hook::set(move || {
        symlink(&victim_for_hook, &sym_for_hook).expect("race symlink journal");
    });
    let err =
        write_contained_bundle_artifact_file_no_replace(&bundle_dir, journal_name, b"new-journal")
            .expect_err("linkat must refuse symlinked journal leaf");
    journal_publish_hook::clear();
    assert!(matches!(err, BlobReadError::OutsideRoot(_)));
    assert!(
        !outside_target.exists(),
        "outside symlink target must never be created"
    );

    // 3. Existing symlink leaf is refused by has/read/remove and never unlinks
    // the outside target.
    fs::write(&outside_target, b"keep-outside-intact").expect("create outside victim");
    assert!(matches!(
        has_contained_bundle_artifact_file(&bundle_dir, journal_name),
        Err(BlobReadError::OutsideRoot(_))
    ));
    assert!(matches!(
        read_contained_bundle_artifact_file(&bundle_dir, journal_name),
        Err(BlobReadError::OutsideRoot(_))
    ));
    assert!(matches!(
        remove_contained_bundle_artifact_file(&bundle_dir, journal_name),
        Err(BlobReadError::OutsideRoot(_))
    ));
    assert_eq!(
        fs::read(&outside_target).expect("outside target untouched"),
        b"keep-outside-intact"
    );
    fs::remove_file(&journal_path).expect("remove test symlink");

    // 4. Concurrent swap of `bundle_dir/artifacts` to a symlink to outside
    // after `artifacts_fd` is pinned publishes strictly into the original
    // physical `artifacts` directory and never into the outside directory.
    let outside_dir = temp.path().join("outside-artifacts-dir");
    fs::create_dir_all(&outside_dir).expect("create outside dir");
    let moved_artifacts = temp.path().join("moved-original-artifacts");
    let artifacts_for_hook = artifacts_dir.clone();
    let moved_for_hook = moved_artifacts.clone();
    let outside_for_hook = outside_dir.clone();
    journal_publish_hook::set(move || {
        fs::rename(&artifacts_for_hook, &moved_for_hook).expect("move original artifacts dir");
        symlink(&outside_for_hook, &artifacts_for_hook)
            .expect("swap artifacts dir with outside symlink");
    });
    write_contained_bundle_artifact_file_no_replace(
        &bundle_dir,
        journal_name,
        b"pinned-journal-bytes",
    )
    .expect("pinned artifacts_fd publishes into original physical directory");
    journal_publish_hook::clear();
    assert!(
        !outside_dir.join(journal_name).exists(),
        "ancestor swap must never redirect journal write into outside directory"
    );
    assert_eq!(
        fs::read(moved_artifacts.join(journal_name)).expect("in original physical dir"),
        b"pinned-journal-bytes"
    );

    // 5. With `bundle_dir/artifacts` now a symlink to `outside_dir`, every
    // journal operation (has/read/write/remove) fails closed as OutsideRoot.
    fs::write(outside_dir.join(journal_name), b"outside-journal").expect("seed outside");
    assert!(matches!(
        has_contained_bundle_artifact_file(&bundle_dir, journal_name),
        Err(BlobReadError::OutsideRoot(_))
    ));
    assert!(matches!(
        read_contained_bundle_artifact_file(&bundle_dir, journal_name),
        Err(BlobReadError::OutsideRoot(_))
    ));
    assert!(matches!(
        write_contained_bundle_artifact_file_no_replace(&bundle_dir, journal_name, b"x"),
        Err(BlobReadError::OutsideRoot(_))
    ));
    assert!(matches!(
        remove_contained_bundle_artifact_file(&bundle_dir, journal_name),
        Err(BlobReadError::OutsideRoot(_))
    ));
    assert_eq!(
        fs::read(outside_dir.join(journal_name)).expect("outside file untouched"),
        b"outside-journal"
    );
}

#[test]
fn transient_recovery_read_error_preserves_journal_refuses_ordinary_write_and_settles_once() {
    let temp = TempDir::new().expect("tempdir");
    let store = test_store(&temp);

    // Create a task with two artifacts so we verify BOTH single-entry audit
    // preservation and that a multi-entry restore never silently omits one
    // entry when a transient I/O or integrity error occurs during recovery.
    let bytes_a = b"multi-restore-blob-alpha\n";
    let bytes_b = b"multi-restore-blob-beta\n";
    let params = TaskCreateParams {
        actor: "human:tester".to_string(),
        parent_id: None,
        title: "Transient recovery read failure".to_string(),
        description: "Fixture".to_string(),
        acceptance_criteria: Vec::new(),
        dependencies: Vec::new(),
        relations: Vec::new(),
        tags: vec!["no-diff-expected".to_string()],
        hold: None,
        required_tools: Vec::new(),
        granted_tools: Vec::new(),
        requires_labels: Vec::new(),
        not_before: None,
        plan: String::new(),
        execution_summary: String::new(),
        context_files: Vec::new(),
        repo_root: None,
        created_by: Some("human:tester".to_string()),
        created_by_model: None,
        planned_by: None,
        implemented_by: None,
        status: TaskStatus::Backlog,
        priority: TaskPriority::Medium,
        complexity: None,
        task_type: TaskType::Chore,
        external_refs: Vec::new(),
        source_task_id: None,
        crew: None,
        crew_source: None,
        orchestrator: None,
        orchestrator_model: None,
        orchestrator_model_source: None,
        origin: None,
        rule_fingerprint: None,
        comments: Vec::new(),
        context_creation: Vec::new(),
        creation_decision: None,
        write_provenance: None,
        initial_artifacts: vec![
            TaskArtifact {
                path: "logs/alpha.log".into(),
                media_type: "text/plain".into(),
                content: bytes_a.to_vec(),
                created_by: Some("human:tester".into()),
            },
            TaskArtifact {
                path: "logs/beta.log".into(),
                media_type: "text/plain".into(),
                content: bytes_b.to_vec(),
                created_by: Some("human:tester".into()),
            },
        ],
    };
    let created = store.create_task(params).expect("create task");
    let task_id = created.id;
    let bundle_dir = store.bundle_store.bundle_path(&task_id).expect("bundle");
    let manifest = store
        .get_task_artifact_manifest(&task_id)
        .expect("manifest")
        .expect("files");
    let blob_a_rel = manifest
        .iter()
        .find(|f| f.path == "logs/alpha.log")
        .expect("alpha")
        .blob
        .clone();
    let blob_b_rel = manifest
        .iter()
        .find(|f| f.path == "logs/beta.log")
        .expect("beta")
        .blob
        .clone();
    let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
    fs::remove_file(artifacts_root.join(&blob_a_rel)).expect("remove alpha blob");
    fs::remove_file(artifacts_root.join(&blob_b_rel)).expect("remove beta blob");

    let source_dir = temp.path().join("sources");
    fs::create_dir_all(&source_dir).expect("create sources");
    fs::write(source_dir.join("alpha.log"), bytes_a).expect("write alpha source");
    fs::write(source_dir.join("beta.log"), bytes_b).expect("write beta source");

    let request = ArtifactBlobRepairRequest {
        task_ids: vec![task_id.clone()],
        source_paths: vec![source_dir],
        acknowledge_loss: false,
        reason: None,
        actor: "human:tester".into(),
        write_provenance: None,
        confirm: true,
    };

    // Crash right after restoring both blobs and committing manifest, before
    // `artifact_blobs_repaired` is appended to events.jsonl.
    fault_hook::arm_after_manifest_fault(Some(task_id.clone()));
    let _ = store
        .repair_artifact_blobs(&request)
        .expect_err("injected crash after manifest commit");
    fault_hook::clear_after_manifest_fault();
    assert!(has_pending_repair_journal(&bundle_dir).expect("journal exists"));
    assert_eq!(
        fs::read(artifacts_root.join(&blob_a_rel)).expect("alpha restored"),
        bytes_a
    );
    assert_eq!(
        fs::read(artifacts_root.join(&blob_b_rel)).expect("beta restored"),
        bytes_b
    );

    // 1. A transient I/O read failure on `logs/beta.log` during ordinary-write
    // recovery must refuse the ordinary write AND preserve the journal without
    // emitting a partial or missing repair event.
    let history_params = TaskHistoryUpdateParams {
        actor: "human:tester".into(),
        status: None,
        status_event: None,
        status_note: None,
        status_decision: None,
        append_history: vec![TaskHistoryEntry {
            at: Utc::now(),
            by: "human:tester".into(),
            event: "updated".into(),
            note: Some("must be refused while recovery read fails".into()),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: None,
            surface: None,
            caller: None,
            actor: None,
        }],
        append_comments: Vec::new(),
        expected_status: None,
        operator_comment: false,
        answers_reopening: false,
        planned_by: None,
        implemented_by: None,
        write_provenance: None,
    };
    blob_read_fault_hook::arm_io_once(blob_b_rel.clone());
    let err = store
        .update_task_history(&task_id, &history_params)
        .expect_err("transient recovery read error must refuse ordinary task mutation");
    blob_read_fault_hook::clear();
    assert!(
        err.to_string().contains("injected transient read error"),
        "unexpected error: {err}"
    );
    assert!(
        has_pending_repair_journal(&bundle_dir).expect("journal preserved after failed write"),
        "pending repair journal must survive a transient recovery read failure"
    );
    let events_after_failed_write = read_events_at(&bundle_dir)
        .expect("events")
        .expect("settled");
    assert!(
        events_after_failed_write
            .iter()
            .all(|ev| ev.event_type != "artifact_blobs_repaired"),
        "no partial repair event may be emitted when recovery read fails"
    );
    assert!(
        events_after_failed_write
            .iter()
            .all(|ev| ev.note.as_deref() != Some("must be refused while recovery read fails")),
        "ordinary task mutation must not commit when journal recovery fails"
    );

    // 2. A transient I/O read failure during a repair retry must likewise
    // fail closed and preserve the journal.
    blob_read_fault_hook::arm_io_once(blob_b_rel.clone());
    let retry_err = store
        .repair_artifact_blobs(&request)
        .expect_err("transient recovery read error must fail repair retry");
    blob_read_fault_hook::clear();
    assert!(
        retry_err
            .to_string()
            .contains("injected transient read error"),
        "unexpected retry error: {retry_err}"
    );
    assert!(
        has_pending_repair_journal(&bundle_dir).expect("journal preserved after failed retry"),
        "journal must remain intact for clean retry"
    );

    // 3. A transient integrity mismatch during recovery must also preserve the
    // journal and refuse settlement rather than silently omitting the entry.
    let beta_disk_path = artifacts_root.join(&blob_b_rel);
    fs::write(&beta_disk_path, b"corrupted-beta-bytes").expect("tamper beta");
    let corrupt_err = store
        .repair_artifact_blobs(&request)
        .expect_err("integrity fault during recovery must fail closed");
    assert!(
        corrupt_err.to_string().contains("journal preserved"),
        "unexpected integrity error: {corrupt_err}"
    );
    assert!(
        has_pending_repair_journal(&bundle_dir).expect("journal preserved after integrity fault")
    );
    // Restore authentic beta bytes before clean retry.
    fs::write(&beta_disk_path, bytes_b).expect("restore authentic beta");

    // 4. Clean retry settles ONE complete event for the original operation_id
    // covering BOTH restored artifacts, clears the journal, and subsequent
    // retries produce zero duplicates.
    store
        .repair_artifact_blobs(&request)
        .expect("clean retry settles journal cleanly");
    assert!(!has_pending_repair_journal(&bundle_dir).expect("journal cleared"));
    let events_settled = read_events_at(&bundle_dir)
        .expect("events")
        .expect("settled");
    let repair_events: Vec<_> = events_settled
        .iter()
        .filter(|ev| ev.event_type == "artifact_blobs_repaired")
        .collect();
    assert_eq!(repair_events.len(), 1, "exactly one complete repair event");
    let note = repair_events[0].note.as_deref().unwrap_or_default();
    assert!(
        note.contains("logs/alpha.log") && note.contains("logs/beta.log"),
        "settled repair event must list both restored blobs, got: {note}"
    );
    assert!(repair_events[0].operation_id.is_some());

    // Subsequent retry is idempotent (no duplicate) and ordinary write succeeds.
    store
        .repair_artifact_blobs(&request)
        .expect("idempotent second retry");
    store
        .update_task_history(&task_id, &history_params)
        .expect("ordinary task mutation now succeeds");
    let events_final = read_events_at(&bundle_dir)
        .expect("events")
        .expect("settled");
    assert_eq!(
        events_final
            .iter()
            .filter(|ev| ev.event_type == "artifact_blobs_repaired")
            .count(),
        1
    );
}

#[cfg(unix)]
#[test]
fn incomplete_source_readdir_error_fails_closed_and_refuses_loss_stamps() {
    let temp = TempDir::new().expect("tempdir");
    let store = test_store(&temp);

    let bytes_a = b"recoverable-source-alpha\n";
    let bytes_b = b"recoverable-source-beta\n";
    let params = TaskCreateParams {
        actor: "human:tester".to_string(),
        parent_id: None,
        title: "Incomplete readdir refusal".to_string(),
        description: "Fixture".to_string(),
        acceptance_criteria: Vec::new(),
        dependencies: Vec::new(),
        relations: Vec::new(),
        tags: vec!["no-diff-expected".to_string()],
        hold: None,
        required_tools: Vec::new(),
        granted_tools: Vec::new(),
        requires_labels: Vec::new(),
        not_before: None,
        plan: String::new(),
        execution_summary: String::new(),
        context_files: Vec::new(),
        repo_root: None,
        created_by: Some("human:tester".to_string()),
        created_by_model: None,
        planned_by: None,
        implemented_by: None,
        status: TaskStatus::Backlog,
        priority: TaskPriority::Medium,
        complexity: None,
        task_type: TaskType::Chore,
        external_refs: Vec::new(),
        source_task_id: None,
        crew: None,
        crew_source: None,
        orchestrator: None,
        orchestrator_model: None,
        orchestrator_model_source: None,
        origin: None,
        rule_fingerprint: None,
        comments: Vec::new(),
        context_creation: Vec::new(),
        creation_decision: None,
        write_provenance: None,
        initial_artifacts: vec![
            TaskArtifact {
                path: "logs/alpha.log".into(),
                media_type: "text/plain".into(),
                content: bytes_a.to_vec(),
                created_by: Some("human:tester".into()),
            },
            TaskArtifact {
                path: "logs/beta.log".into(),
                media_type: "text/plain".into(),
                content: bytes_b.to_vec(),
                created_by: Some("human:tester".into()),
            },
        ],
    };
    let created = store.create_task(params).expect("create task");
    let task_id = created.id;
    let bundle_dir = store.bundle_store.bundle_path(&task_id).expect("bundle");
    let manifest = store
        .get_task_artifact_manifest(&task_id)
        .expect("manifest")
        .expect("files");
    let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
    for file in &manifest {
        fs::remove_file(artifacts_root.join(&file.blob)).expect("remove blob");
    }

    let source_dir = temp.path().join("recovery-sources");
    fs::create_dir_all(&source_dir).expect("create source dir");
    fs::write(source_dir.join("alpha.log"), bytes_a).expect("write alpha");
    fs::write(source_dir.join("beta.log"), bytes_b).expect("write beta");

    let request = ArtifactBlobRepairRequest {
        task_ids: vec![task_id.clone()],
        source_paths: vec![source_dir],
        acknowledge_loss: true,
        reason: Some("must never stamp when readdir fails mid-scan".into()),
        actor: "human:tester".into(),
        write_provenance: None,
        confirm: true,
    };

    // Inject EIO on `readdir` AFTER 1 entry has been enumerated (partial inventory).
    fault_hook::arm_readdir_errno_after(1, libc::EIO);
    let err = store
        .repair_artifact_blobs(&request)
        .expect_err("partial source directory readdir failure must fail closed");
    fault_hook::clear_readdir_errno();
    assert!(
        err.to_string().contains("read source directory"),
        "expected source directory enumeration error, got: {err}"
    );

    // Task state must be completely untouched: zero payload_loss stamps, zero
    // restored blobs, zero repair events, zero leftover journals.
    let manifest_after = store
        .get_task_artifact_manifest(&task_id)
        .expect("manifest after failed scan")
        .expect("files");
    for file in &manifest_after {
        assert!(
            file.payload_loss.is_none(),
            "incomplete source scan must never stamp payload_loss on {}",
            file.path
        );
        assert!(
            !artifacts_root.join(&file.blob).exists(),
            "blob {} must not be mutated on failed scan",
            file.path
        );
    }
    assert!(!has_pending_repair_journal(&bundle_dir).expect("no journal"));
    let events_after = read_events_at(&bundle_dir)
        .expect("events")
        .expect("settled");
    assert!(
        events_after
            .iter()
            .all(|ev| ev.event_type != "artifact_blobs_repaired"),
        "no repair event may be recorded when source scan fails"
    );

    // Clean retry without injected readdir failure restores both blobs with
    // zero loss acknowledgments.
    let report = store
        .repair_artifact_blobs(&request)
        .expect("clean retry restores both blobs");
    assert_eq!(report.restored_entries, 2);
    assert_eq!(report.newly_acknowledged_entries, 0);
}

#[cfg(unix)]
#[test]
fn unix_fifo_special_files_are_refused_without_blocking_on_journal_blob_and_source_reads() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    fn make_fifo(path: &Path) {
        let c_path = CString::new(path.as_os_str().as_bytes()).expect("cstr fifo path");
        // SAFETY: `c_path` is a valid NUL-terminated path with mode 0o600.
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        assert_eq!(
            rc,
            0,
            "mkfifo({}) failed: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
    }

    let temp = TempDir::new().expect("tempdir");
    let store = test_store(&temp);
    let bytes = b"fifo-test-artifact-bytes\n";
    let (task_id, bundle_dir, blob_path) =
        create_task_with_artifact(&store, "logs/fifo.log", bytes);
    let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
    let manifest = store
        .get_task_artifact_manifest(&task_id)
        .expect("manifest")
        .expect("files");
    let blob_rel = manifest[0].blob.clone();

    // 1. Journal path replaced with a FIFO: direct descriptor read AND an
    // ordinary task mutation (which runs journal recovery under `with_task_lock`)
    // must fail immediately without blocking on a FIFO writer.
    let journal_path = artifacts_root.join(".repair-pending.yaml");
    make_fifo(&journal_path);
    let journal_err = read_contained_bundle_artifact_file(&bundle_dir, ".repair-pending.yaml")
        .expect_err("FIFO journal read must fail immediately");
    assert!(
        OrbitError::from(journal_err)
            .to_string()
            .contains("is not regular")
    );
    let history_params = TaskHistoryUpdateParams {
        actor: "human:tester".into(),
        status: None,
        status_event: None,
        status_note: None,
        status_decision: None,
        append_history: vec![TaskHistoryEntry {
            at: Utc::now(),
            by: "human:tester".into(),
            event: "updated".into(),
            note: Some("ordinary write under FIFO journal".into()),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: None,
            surface: None,
            caller: None,
            actor: None,
        }],
        append_comments: Vec::new(),
        expected_status: None,
        operator_comment: false,
        answers_reopening: false,
        planned_by: None,
        implemented_by: None,
        write_provenance: None,
    };
    let locked_err = store
        .update_task_history(&task_id, &history_params)
        .expect_err("with_task_lock recovery must refuse FIFO journal without stalling");
    assert!(
        locked_err.to_string().contains("is not regular"),
        "unexpected FIFO journal error: {locked_err}"
    );
    fs::remove_file(&journal_path).expect("remove FIFO journal");

    // 2. Blob path replaced with a FIFO: descriptor blob read AND dry-run/confirm
    // inspection must refuse immediately without blocking.
    fs::remove_file(&blob_path).expect("remove regular blob");
    make_fifo(&blob_path);
    let blob_err = read_contained_artifact_blob(&artifacts_root, &blob_rel)
        .expect_err("FIFO blob read must fail immediately");
    assert!(
        OrbitError::from(blob_err)
            .to_string()
            .contains("is not a regular file")
    );
    let preview_err = store
        .repair_artifact_blobs(&ArtifactBlobRepairRequest {
            task_ids: vec![task_id.clone()],
            source_paths: vec![],
            acknowledge_loss: false,
            reason: None,
            actor: "human:tester".into(),
            write_provenance: None,
            confirm: false,
        })
        .expect_err("dry-run inspection must refuse FIFO blob without blocking");
    assert!(
        preview_err.to_string().contains("is not a regular file"),
        "unexpected FIFO blob preview error: {preview_err}"
    );
    fs::remove_file(&blob_path).expect("remove FIFO blob");

    // 3. Direct `--source <fifo>` is refused immediately without blocking.
    let direct_fifo = temp.path().join("direct.fifo");
    make_fifo(&direct_fifo);
    let direct_err = store
        .repair_artifact_blobs(&ArtifactBlobRepairRequest {
            task_ids: vec![task_id.clone()],
            source_paths: vec![direct_fifo],
            acknowledge_loss: false,
            reason: None,
            actor: "human:tester".into(),
            write_provenance: None,
            confirm: false,
        })
        .expect_err("direct FIFO source must be refused without blocking");
    assert!(
        direct_err
            .to_string()
            .contains("must be a regular file or directory"),
        "unexpected direct FIFO source error: {direct_err}"
    );

    // 4. Raced regular source file swapped to a FIFO right before `openat` in
    // `open_source_no_follow` must be refused immediately (O_NONBLOCK + fstat).
    let raced_file = temp.path().join("raced-source.log");
    fs::write(&raced_file, bytes).expect("write initial regular source");
    fault_hook::set_before_source_file_open(|path| {
        fs::remove_file(path).expect("remove regular before openat");
        make_fifo(path);
    });
    let raced_file_err = store
        .repair_artifact_blobs(&ArtifactBlobRepairRequest {
            task_ids: vec![task_id.clone()],
            source_paths: vec![raced_file],
            acknowledge_loss: false,
            reason: None,
            actor: "human:tester".into(),
            write_provenance: None,
            confirm: false,
        })
        .expect_err("raced FIFO source file must be refused without blocking");
    fault_hook::clear_before_source_file_open();
    assert!(
        raced_file_err
            .to_string()
            .contains("must be a regular file or directory"),
        "unexpected raced FIFO file error: {raced_file_err}"
    );

    // 5. Raced regular file inside a `--source` directory swapped to a FIFO
    // right before `openat` in `scan_source_dir_fd` must be refused immediately.
    let raced_dir = temp.path().join("raced-source-dir");
    fs::create_dir_all(&raced_dir).expect("create raced dir");
    fs::write(raced_dir.join("candidate.log"), bytes).expect("write candidate");
    fault_hook::set_before_source_file_open(|path| {
        fs::remove_file(path).expect("remove dir candidate before openat");
        make_fifo(path);
    });
    let raced_dir_err = store
        .repair_artifact_blobs(&ArtifactBlobRepairRequest {
            task_ids: vec![task_id],
            source_paths: vec![raced_dir],
            acknowledge_loss: false,
            reason: None,
            actor: "human:tester".into(),
            write_provenance: None,
            confirm: false,
        })
        .expect_err("raced FIFO inside source dir must be refused without blocking");
    fault_hook::clear_before_source_file_open();
    assert!(
        raced_dir_err.to_string().contains("is not a regular file"),
        "unexpected raced FIFO dir error: {raced_dir_err}"
    );
}

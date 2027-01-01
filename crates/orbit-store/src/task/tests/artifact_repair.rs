//! Security regression tests for `TaskV2Store::repair_artifact_blobs`:
//! crash recovery between manifest commit and repair history emission,
//! under-lock manifest identity drift refusal, and Unix descriptor-pinned
//! atomic `linkat` publication against concurrent leaf/ancestor substitution.

use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_types::task::{
    ArtifactManifestV2, TASK_ARTIFACTS_DIR_NAME, TaskArtifact, TaskPriority, TaskStatus, TaskType,
};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use tempfile::{TempDir, tempdir};

use crate::Store;
use crate::boundary::TaskCommitBoundary;
use crate::contract::{ArtifactBlobRepairRequest, TaskCreateParams};
use crate::driver::file::task_bundle::artifact_blob::{
    BlobReadError, restored_blob_publish_hook, write_contained_restored_artifact_blob,
};
use crate::driver::file::task_bundle::read_events_at;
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

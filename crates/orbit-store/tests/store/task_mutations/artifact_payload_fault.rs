use orbit_common::ArtifactPayloadFault;
use orbit_common::OrbitError;
use orbit_store::contract::ArtifactBlobRepairRequest;
use orbit_store::contract::TaskArtifactUpdateParams;
use orbit_types::task::TASK_ARTIFACT_MANIFEST_FILE_NAME;
use orbit_types::task::TASK_ARTIFACTS_DIR_NAME;
use orbit_types::task::TaskArtifact;
use orbit_types::task::TaskStatus;
use std::fs;
use tempfile::tempdir;

use super::bundle_path;
use super::create_params;
use super::store;
use super::support;

fn assert_missing_fault_with_doctor_hint(error: OrbitError, task_id: &str) {
    let text = error.to_string();
    assert!(
        matches!(
            &error,
            OrbitError::TaskBundleCorrupt {
                task_id: err_task_id,
                payload_fault: Some(ArtifactPayloadFault::Missing),
                ..
            } if err_task_id == task_id
        ),
        "expected Missing TaskBundleCorrupt for {task_id}, got: {error:?}"
    );
    assert!(
        text.contains("artifact manifest references missing file"),
        "missing prefix: {text}"
    );
    assert!(
        text.contains(&format!("orbit doctor artifact-blobs --task {task_id}")),
        "missing doctor command with task id: {text}"
    );
    assert!(
        text.contains("--source")
            && text.contains("--acknowledge-loss")
            && text.contains("--confirm"),
        "missing repair options: {text}"
    );
}

fn assert_tampered_fault_without_doctor_hint(
    error: OrbitError,
    expected_fault: ArtifactPayloadFault,
    expected_fragment: &str,
) {
    let text = error.to_string();
    assert!(
        matches!(
            &error,
            OrbitError::TaskBundleCorrupt {
                payload_fault: Some(fault),
                ..
            } if *fault == expected_fault
        ),
        "expected {expected_fault:?} TaskBundleCorrupt, got: {error:?}"
    );
    assert!(
        text.contains(expected_fragment),
        "missing '{expected_fragment}': {text}"
    );
    assert!(
        !text.contains("orbit doctor artifact-blobs"),
        "tampered fault must not include doctor hint: {text}"
    );
}

#[test]
fn artifact_payload_faults_name_doctor_only_for_unacknowledged_missing_blobs() {
    if !support::isolated(
        "artifact_payload_fault::artifact_payload_faults_name_doctor_only_for_unacknowledged_missing_blobs",
    ) {
        return;
    }
    let temp = tempdir().expect("temporary directory");
    let store = store(&temp);
    let task_id = store
        .task
        .create_task(create_params("Artifact fault fixture", TaskStatus::Backlog))
        .expect("create task")
        .id;
    let payload = b"healthy ci log\n";
    let artifact_name = "ci-fast.log";
    store
        .artifact
        .upsert_task_artifacts(
            &task_id,
            TaskArtifactUpdateParams {
                actor: "tester".to_string(),
                upsert_artifacts: vec![TaskArtifact {
                    path: artifact_name.to_string(),
                    media_type: "text/plain".to_string(),
                    content: payload.to_vec(),
                    created_by: Some("tester".to_string()),
                }],
                ..Default::default()
            },
        )
        .expect("write artifact");

    let file = store
        .artifact
        .get_task_artifact_manifest(&task_id)
        .expect("manifest read")
        .expect("manifest exists")
        .into_iter()
        .next()
        .expect("one artifact entry");
    let artifact_dir = bundle_path(&task_id).join(TASK_ARTIFACTS_DIR_NAME);
    let blob_path = artifact_dir.join(&file.blob);
    let manifest_path = artifact_dir.join(TASK_ARTIFACT_MANIFEST_FILE_NAME);
    let original_manifest = fs::read_to_string(&manifest_path).expect("read original manifest");

    // Healthy blob succeeds on full bundle read, single-blob read, and verify.
    let task = store
        .task
        .get_task(&task_id)
        .expect("healthy get_task")
        .expect("task present");
    assert_eq!(task.id, task_id);
    let read = store
        .artifact
        .get_task_artifact(&task_id, artifact_name)
        .expect("healthy get_task_artifact")
        .expect("artifact present");
    assert_eq!(read.content, payload);
    store
        .artifact
        .verify_manifest_artifact(&task_id, &file)
        .expect("healthy verify_manifest_artifact");

    // Unacknowledged missing blob fails with TaskBundleCorrupt + doctor hint.
    fs::remove_file(&blob_path).expect("remove fixture blob");
    assert_missing_fault_with_doctor_hint(
        store.task.get_task(&task_id).expect_err("missing get_task"),
        &task_id,
    );
    assert_missing_fault_with_doctor_hint(
        store
            .artifact
            .get_task_artifact(&task_id, artifact_name)
            .expect_err("missing get_task_artifact"),
        &task_id,
    );
    assert_missing_fault_with_doctor_hint(
        store
            .artifact
            .verify_manifest_artifact(&task_id, &file)
            .expect_err("missing verify_manifest_artifact"),
        &task_id,
    );

    // Operator-acknowledged loss remains readable for full/verify reads and
    // returns an honest unavailable store error on direct payload read.
    store
        .artifact
        .repair_artifact_blobs(&ArtifactBlobRepairRequest {
            task_ids: vec![task_id.clone()],
            source_paths: Vec::new(),
            acknowledge_loss: true,
            reason: Some("fixture blob removed".to_string()),
            actor: "human:tester".to_string(),
            write_provenance: None,
            confirm: true,
        })
        .expect("acknowledge missing blob");
    let ack_file = store
        .artifact
        .get_task_artifact_manifest(&task_id)
        .expect("ack manifest read")
        .expect("ack manifest exists")
        .into_iter()
        .next()
        .expect("one ack artifact entry");
    store
        .task
        .get_task(&task_id)
        .expect("acknowledged-loss get_task succeeds");
    store
        .artifact
        .verify_manifest_artifact(&task_id, &ack_file)
        .expect("acknowledged-loss verify_manifest_artifact succeeds");
    let ack_err = store
        .artifact
        .get_task_artifact(&task_id, artifact_name)
        .expect_err("acknowledged-loss get_task_artifact reports unavailable");
    assert!(
        matches!(
            ack_err,
            OrbitError::ArtifactPayloadAcknowledgedLost(ref msg)
                if msg.contains("operator-acknowledged loss")
        ),
        "expected typed acknowledged-loss error, got: {ack_err:?}"
    );
    assert!(!ack_err.to_string().contains("orbit doctor artifact-blobs"));

    // Restore original unacknowledged manifest to verify tampered blobs fail
    // closed without the doctor hint.
    fs::write(&manifest_path, original_manifest).expect("restore live manifest");

    // Size mismatch.
    fs::write(&blob_path, b"short").expect("write wrong-size blob");
    assert_tampered_fault_without_doctor_hint(
        store.task.get_task(&task_id).expect_err("size get_task"),
        ArtifactPayloadFault::SizeMismatch,
        "artifact manifest size mismatch for",
    );
    assert_tampered_fault_without_doctor_hint(
        store
            .artifact
            .get_task_artifact(&task_id, artifact_name)
            .expect_err("size get_task_artifact"),
        ArtifactPayloadFault::SizeMismatch,
        "artifact manifest size mismatch for",
    );
    assert_tampered_fault_without_doctor_hint(
        store
            .artifact
            .verify_manifest_artifact(&task_id, &file)
            .expect_err("size verify_manifest_artifact"),
        ArtifactPayloadFault::SizeMismatch,
        "artifact manifest size mismatch for",
    );

    // Digest mismatch (same byte length, altered content).
    let mut tampered = payload.to_vec();
    tampered[0] ^= 0x01;
    fs::write(&blob_path, &tampered).expect("write tampered blob");
    assert_tampered_fault_without_doctor_hint(
        store.task.get_task(&task_id).expect_err("digest get_task"),
        ArtifactPayloadFault::DigestMismatch,
        "artifact manifest sha256 mismatch for",
    );
    assert_tampered_fault_without_doctor_hint(
        store
            .artifact
            .get_task_artifact(&task_id, artifact_name)
            .expect_err("digest get_task_artifact"),
        ArtifactPayloadFault::DigestMismatch,
        "artifact manifest sha256 mismatch for",
    );
    assert_tampered_fault_without_doctor_hint(
        store
            .artifact
            .verify_manifest_artifact(&task_id, &file)
            .expect_err("digest verify_manifest_artifact"),
        ArtifactPayloadFault::DigestMismatch,
        "artifact manifest sha256 mismatch for",
    );
}

//! Pure task-bundle file persistence: codecs, atomic publication, and bundle
//! stable lock identity. Registry coordination lives in the task repository.

pub(crate) mod artifact_blob;
pub(crate) mod bundle_io;
mod lock;
mod migrations;
mod types;

pub(crate) use bundle_io::{
    BundleWriteLedger, EnvelopeSettlement, ManifestBlobReadFailure, PENDING_WRITE_FILE_NAME,
    PendingWriteGuard, acknowledged_loss_error, append_jsonl_rows, check_envelope_pending_write,
    cleanup_partial_bundle_best_effort, is_unpublished_stub, jsonl_valid_prefix_len,
    manifest_payload_fault_message, publish_envelope, read_artifact_manifest_at, read_bundle_at,
    read_bundle_for_owner_at, read_bundle_lightweight_at, read_comments_at, read_envelope_at,
    read_events_at, read_search_docs_at, read_task_search_fields_at, read_verified_manifest_blob,
    reap_unpublished_stub, recover_pending_bundle_at, recover_pending_write, replace_bundle_at,
    truncate_jsonl_file, validate_log_bound, verify_manifest_blob_entry, write_bundle_at,
    write_bundle_with_artifacts_at, write_bundle_with_inline_artifacts_at,
};
pub(crate) use lock::{bundle_lock_target, bundle_writer_holds};
pub(crate) use types::{TaskBundleV2, TaskDocumentV2, TaskSearchDocs};

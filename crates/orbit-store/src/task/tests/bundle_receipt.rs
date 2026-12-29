//! A task bundle write records its step as prepared before it changes a
//! file, commits at a point the journal can prove, and leaves its journal
//! until the host store holds its receipt. Interruptions on both sides of
//! the publication, of the receipt and of the journal's removal settle to
//! exactly one receipt; evidence that cannot be decided is kept, never
//! guessed. A crash is simulated by forgetting the write, which skips every
//! step it would still take.

use orbit_common::OrbitError;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::task::{
    ArtifactManifestV2, TASK_ARTIFACT_MANIFEST_FILE_NAME, TASK_ARTIFACT_SCHEMA_VERSION,
    TASK_ARTIFACTS_DIR_NAME, TASK_COMMENTS_FILE_NAME, TaskArtifact, TaskCommentRowV2,
    TaskEnvelopeV2,
};
use std::path::PathBuf;

use super::v2::{TaskStatus, TempDir, create_params, store};
use crate::contract::{
    AuditEventInsertParams, AuditReservationParams, AuditStep, AuditStepOutcome, AuditStepRef,
    BundleWriteReceipt, TaskArtifactUpdateParams,
};
use crate::driver::file::task_bundle::{
    BundleWriteLedger, PENDING_WRITE_FILE_NAME, append_jsonl_rows, publish_envelope,
    read_bundle_at, read_envelope_at,
};
use crate::repository::task_bundle::StatusWrite;
use crate::task::TaskV2Store;
use crate::{AuditStepScope, Store};

const CALL: &str = "exec-bundle-call";

struct Fixture {
    temp: TempDir,
    tasks: TaskV2Store,
    host: Store,
    id: String,
    dir: PathBuf,
}

impl Fixture {
    /// A task, and a reserved call in the host store its writes run under.
    fn new() -> Self {
        let temp = TempDir::new().expect("temp dir");
        let tasks = store(&temp);
        let id = tasks
            .create_task(create_params("Receipts", TaskStatus::Backlog))
            .expect("create task")
            .id
            .to_string();
        let host = Store::open(&temp.path().join("orbit.db")).expect("open host store");
        host.write(|tx| tx.audit_reservation().insert(&reserved_call(CALL)))
            .expect("reserve the call");
        let dir = tasks.bundle_store.bundle_path(&id).expect("bundle path");
        Self {
            temp,
            tasks,
            host,
            id,
            dir,
        }
    }

    fn steps(&self) -> Vec<AuditStep> {
        self.host
            .read()
            .expect("read")
            .audit_step()
            .list(CALL)
            .expect("list steps")
    }

    fn comments(&self) -> usize {
        read_bundle_at(&self.dir)
            .expect("read bundle")
            .comments
            .len()
    }

    fn journal(&self) -> bool {
        self.dir.join(PENDING_WRITE_FILE_NAME).exists()
    }

    /// Run the next writer's settlement, as every bundle writer does first.
    fn settle(&self) -> Result<(), OrbitError> {
        self.tasks
            .bundle_store
            .with_bundle_write_lock(&self.id, || Ok(()))
    }

    fn append_comment(&self, comment_id: &str) {
        append_jsonl_rows(
            &self.dir.join(TASK_COMMENTS_FILE_NAME),
            &[TaskCommentRowV2 {
                actor: None,
                schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                comment_id: comment_id.to_string(),
                at: chrono::Utc::now(),
                by: "codex".into(),
                body: "a write's row".into(),
                operation_id: None,
            }],
        )
        .expect("append comment");
    }

    /// The envelope on disk with a later `updated_at`, so publishing it
    /// changes `task.yaml`.
    fn later_envelope(&self, seconds: i64) -> TaskEnvelopeV2 {
        let mut envelope = read_envelope_at(&self.dir).expect("read envelope");
        envelope.updated_at += chrono::Duration::seconds(seconds);
        envelope
    }

    /// Make every receipt the host store is asked to store fail.
    fn refuse_receipts(&self) {
        self.host
            .write(|tx| {
                tx.connection()
                    .execute_batch(
                        "CREATE TRIGGER refuse_receipts BEFORE UPDATE ON audit_steps
                         BEGIN SELECT RAISE(ABORT, 'receipt store down'); END;",
                    )
                    .map_err(sqlite_store_error)
            })
            .expect("install the failing receipt trigger");
    }

    /// Put one artifact through the task store, as `orbit.task.artifact.put`
    /// does.
    fn put_artifact(&self, path: &str, content: &str) -> Result<(), OrbitError> {
        self.tasks.upsert_task_artifacts(
            &self.id,
            &TaskArtifactUpdateParams {
                origin: None,
                actor: "codex".into(),
                owner_run_id: None,
                writer: None,
                upsert_artifacts: vec![TaskArtifact {
                    path: path.into(),
                    content: content.as_bytes().to_vec(),
                    media_type: "text/plain".into(),
                    created_by: None,
                }],
                write_provenance: None,
            },
        )
    }

    /// The manifest a reader is shown.
    fn manifest(&self) -> Result<ArtifactManifestV2, OrbitError> {
        Ok(self
            .tasks
            .bundle_store
            .read_artifact_manifest(&self.id)?
            .expect("a manifest"))
    }

    fn accept_receipts(&self) {
        self.host
            .write(|tx| {
                tx.connection()
                    .execute_batch("DROP TRIGGER refuse_receipts")
                    .map_err(sqlite_store_error)
            })
            .expect("remove the failing receipt trigger");
    }
}

/// `manifest` with its first file attributed to `by`: a different
/// manifest naming the same blobs.
fn reattributed(manifest: &ArtifactManifestV2, by: &str) -> ArtifactManifestV2 {
    let mut manifest = manifest.clone();
    manifest.files[0].created_by = by.to_string();
    manifest
}

fn reserved_call(execution_id: &str) -> AuditReservationParams {
    AuditReservationParams {
        execution_id: execution_id.to_string(),
        tool_name: "orbit.task.update".to_string(),
        entry_point: "run".to_string(),
        role: "codex".to_string(),
        workspace_id: Some("ws".to_string()),
        task_id: None,
        job_run_id: None,
        activity_id: None,
        pid: std::process::id(),
        pid_start_time: None,
        peer_pid: None,
        host: None,
        target: Some(crate::contract::AUDIT_RESERVATION_NO_TARGET.to_string()),
        destination_workspace_id: None,
    }
}

fn final_row(execution_id: &str) -> AuditEventInsertParams {
    AuditEventInsertParams {
        execution_id: execution_id.to_string(),
        command: "tool".to_string(),
        subcommand: Some("run".to_string()),
        tool_name: Some("orbit.task.update".to_string()),
        target_type: Some("tool".to_string()),
        target_id: Some("orbit.task.update".to_string()),
        role: "codex".to_string(),
        status: orbit_types::telemetry::AuditEventStatus::Failure,
        exit_code: 1,
        duration_ms: 1,
        working_directory: ".".to_string(),
        arguments_json: None,
        stdout_truncated: None,
        stderr_truncated: None,
        error_message: Some("the call failed after its bundle write".to_string()),
        host: None,
        pid: std::process::id(),
        session_id: None,
        workspace_id: Some("ws".to_string()),
        caller_machine_id: None,
        caller_machine_name: None,
        process_machine_id: None,
        process_machine_name: None,
        transport: None,
        effective_capabilities: Default::default(),
        origin_session_id: None,
        mcp_call_id: None,
        lease_id: None,
        task_id: None,
        job_run_id: None,
        activity_id: None,
        step_index: None,
    }
}

fn outcomes(steps: &[AuditStep]) -> Vec<(i64, AuditStepOutcome)> {
    steps.iter().map(|step| (step.step, step.outcome)).collect()
}

#[test]
fn bundle_writes_record_a_prepared_step_then_one_receipt_each() {
    let fixture = Fixture::new();
    let _call = AuditStepScope::record_for(CALL);

    // A write that publishes a changed envelope commits there.
    let mut write = fixture
        .tasks
        .bundle_store
        .begin_pending_write(&fixture.id, StatusWrite::Kept)
        .expect("begin");
    assert!(
        fixture.journal(),
        "the journal is written before any change"
    );
    let prepared = fixture.steps();
    assert_eq!(outcomes(&prepared), vec![(1, AuditStepOutcome::Prepared)]);
    assert_eq!(prepared[0].kind, "task_bundle");
    assert_eq!(prepared[0].target.as_deref(), Some(fixture.id.as_str()));
    let first_generation = prepared[0].generation.expect("a generation");
    fixture.append_comment("published");
    fixture
        .tasks
        .bundle_store
        .publish_pending_envelope(&mut write, &fixture.id, &fixture.later_envelope(1))
        .expect("publish");
    write.finish().expect("finish");
    drop(write);
    assert!(
        !fixture.journal(),
        "the receipt is stored, then the journal goes"
    );

    // A write that leaves `task.yaml` alone commits by the journal's phase.
    let before = fixture.comments();
    let mut write = fixture
        .tasks
        .bundle_store
        .begin_pending_write(&fixture.id, StatusWrite::Kept)
        .expect("begin");
    fixture.append_comment("unpublished");
    write.finish().expect("finish");
    drop(write);
    assert_eq!(fixture.comments(), before + 1, "the committed row stays");

    // A write that fails before its commit point rolls back with a receipt.
    let write = fixture
        .tasks
        .bundle_store
        .begin_pending_write(&fixture.id, StatusWrite::Kept)
        .expect("begin");
    fixture.append_comment("rolled back");
    drop(write);
    assert_eq!(
        fixture.comments(),
        before + 1,
        "the rolled-back row is gone"
    );
    assert!(!fixture.journal());

    let steps = fixture.steps();
    assert_eq!(
        outcomes(&steps),
        vec![
            (1, AuditStepOutcome::Committed),
            (2, AuditStepOutcome::Committed),
            (3, AuditStepOutcome::Aborted),
        ]
    );
    let generations: Vec<i64> = steps.iter().filter_map(|step| step.generation).collect();
    assert_eq!(
        generations,
        vec![first_generation, first_generation + 1, first_generation + 2],
        "every write takes the next generation"
    );
}

#[test]
fn a_write_outside_a_reserved_call_takes_a_generation_and_records_no_step() {
    let fixture = Fixture::new();
    let mut write = fixture
        .tasks
        .bundle_store
        .begin_pending_write(&fixture.id, StatusWrite::Kept)
        .expect("begin");
    write.finish().expect("finish");
    drop(write);
    assert!(fixture.steps().is_empty());
    assert!(!fixture.journal());

    let _call = AuditStepScope::record_for(CALL);
    let mut write = fixture
        .tasks
        .bundle_store
        .begin_pending_write(&fixture.id, StatusWrite::Kept)
        .expect("begin");
    write.finish().expect("finish");
    drop(write);
    assert_eq!(
        fixture.steps()[0].generation,
        Some(2),
        "a write outside a call still used generation 1"
    );
}

#[test]
fn an_interrupted_write_is_settled_by_the_next_writer_before_it_changes_anything() {
    let fixture = Fixture::new();
    let before = fixture.comments();
    {
        let _call = AuditStepScope::record_for(CALL);
        // Interrupted before its commit point.
        let write = fixture
            .tasks
            .bundle_store
            .begin_pending_write(&fixture.id, StatusWrite::Kept)
            .expect("begin");
        fixture.append_comment("never committed");
        std::mem::forget(write);
    }
    assert_eq!(fixture.comments(), before, "a reader sees the pre-image");
    assert_eq!(
        outcomes(&fixture.steps()),
        vec![(1, AuditStepOutcome::Prepared)],
        "until it is settled the step's outcome is unknown"
    );
    fixture.settle().expect("settle");
    assert!(!fixture.journal());
    assert_eq!(fixture.comments(), before);
    assert_eq!(
        outcomes(&fixture.steps()),
        vec![(1, AuditStepOutcome::Aborted)]
    );

    {
        let _call = AuditStepScope::record_for(CALL);
        // Interrupted after its publication, before its receipt.
        let mut write = fixture
            .tasks
            .bundle_store
            .begin_pending_write(&fixture.id, StatusWrite::Kept)
            .expect("begin");
        fixture.append_comment("published");
        fixture
            .tasks
            .bundle_store
            .publish_pending_envelope(&mut write, &fixture.id, &fixture.later_envelope(5))
            .expect("publish");
        std::mem::forget(write);
    }
    assert!(
        read_bundle_at(&fixture.dir).is_err(),
        "a reader cannot show a publication that may not be durable yet"
    );
    // A later write by another call settles the first one before its own.
    let _other = AuditStepScope::record_for("exec-other");
    fixture.settle().expect("settle");
    assert!(!fixture.journal());
    assert_eq!(fixture.comments(), before + 1, "the committed row stays");
    assert_eq!(
        outcomes(&fixture.steps()),
        vec![
            (1, AuditStepOutcome::Aborted),
            (2, AuditStepOutcome::Committed)
        ]
    );
}

#[test]
fn a_receipt_that_cannot_be_stored_keeps_the_journal_and_the_commit() {
    let fixture = Fixture::new();
    let before = fixture.comments();
    let _call = AuditStepScope::record_for(CALL);
    let mut write = fixture
        .tasks
        .bundle_store
        .begin_pending_write(&fixture.id, StatusWrite::Kept)
        .expect("begin");
    fixture.append_comment("committed in place");
    fixture.refuse_receipts();
    // The commit point is the journal's phase; the receipt fails after it.
    write.finish().expect("a committed write succeeds");
    drop(write);
    assert!(fixture.journal(), "the journal stays without its receipt");
    assert_eq!(
        fixture.comments(),
        before + 1,
        "a reader shows the write committed in place"
    );
    assert_eq!(
        outcomes(&fixture.steps()),
        vec![(1, AuditStepOutcome::Prepared)]
    );
    assert!(
        fixture.settle().is_err(),
        "the next writer waits for the receipt"
    );
    assert!(fixture.journal());

    fixture.accept_receipts();
    fixture.settle().expect("settle");
    assert!(!fixture.journal());
    assert_eq!(
        fixture.comments(),
        before + 1,
        "the committed rows are not rolled back once the journal is settled"
    );
    assert_eq!(
        outcomes(&fixture.steps()),
        vec![(1, AuditStepOutcome::Committed)]
    );
}

#[test]
fn a_rollback_whose_receipt_cannot_be_stored_keeps_the_journal() {
    let fixture = Fixture::new();
    let before = fixture.comments();
    {
        let _call = AuditStepScope::record_for(CALL);
        let write = fixture
            .tasks
            .bundle_store
            .begin_pending_write(&fixture.id, StatusWrite::Kept)
            .expect("begin");
        fixture.append_comment("never committed");
        std::mem::forget(write);
    }
    fixture.refuse_receipts();
    assert!(
        fixture.settle().is_err(),
        "no rollback is settled without its receipt"
    );
    assert!(fixture.journal(), "the journal stays");
    assert_eq!(fixture.comments(), before, "the bundle shows its pre-image");
    assert_eq!(
        outcomes(&fixture.steps()),
        vec![(1, AuditStepOutcome::Prepared)]
    );

    fixture.accept_receipts();
    fixture.settle().expect("a repeated rollback settles");
    assert!(!fixture.journal());
    assert_eq!(fixture.comments(), before);
    assert_eq!(
        outcomes(&fixture.steps()),
        vec![(1, AuditStepOutcome::Aborted)]
    );
}

#[test]
fn repeated_recovery_accepts_the_same_receipt_once_and_refuses_another() {
    let fixture = Fixture::new();
    let interrupted_after_publication = |seconds: i64| {
        let _call = AuditStepScope::record_for(CALL);
        let mut write = fixture
            .tasks
            .bundle_store
            .begin_pending_write(&fixture.id, StatusWrite::Kept)
            .expect("begin");
        fixture
            .tasks
            .bundle_store
            .publish_pending_envelope(&mut write, &fixture.id, &fixture.later_envelope(seconds))
            .expect("publish");
        std::mem::forget(write);
        fixture.steps().last().expect("a step").clone()
    };

    // A recovery that stored the receipt and stopped before removing the
    // journal: the next one stores the same receipt again, which changes
    // nothing, and removes the journal.
    let step = interrupted_after_publication(1);
    let step_ref = AuditStepRef {
        execution_id: CALL.to_string(),
        step: step.step,
    };
    (&fixture.host as &dyn BundleWriteLedger)
        .settle(&BundleWriteReceipt {
            step: &step_ref,
            target: &fixture.id,
            generation: step.generation.expect("a generation"),
            outcome: AuditStepOutcome::Committed,
        })
        .expect("first receipt");
    fixture.settle().expect("the same receipt again");
    assert!(!fixture.journal());
    assert_eq!(
        outcomes(&fixture.steps()),
        vec![(1, AuditStepOutcome::Committed)]
    );

    // Evidence that says the write rolled back when the journal proves it
    // committed is refused, and the journal is kept.
    let step = interrupted_after_publication(2);
    let step_ref = AuditStepRef {
        execution_id: CALL.to_string(),
        step: step.step,
    };
    let receipt = BundleWriteReceipt {
        step: &step_ref,
        target: &fixture.id,
        generation: step.generation.expect("a generation"),
        outcome: AuditStepOutcome::Aborted,
    };
    (&fixture.host as &dyn BundleWriteLedger)
        .settle(&receipt)
        .expect("a conflicting receipt from elsewhere");
    let refused = fixture.settle().expect_err("the conflict is refused");
    assert!(
        refused.to_string().contains("conflicting receipt"),
        "{refused}"
    );
    assert!(fixture.journal(), "the journal is kept as evidence");
}

#[test]
fn an_envelope_the_journal_does_not_know_is_unknown_and_kept_as_found() {
    let fixture = Fixture::new();
    {
        let _call = AuditStepScope::record_for(CALL);
        let mut write = fixture
            .tasks
            .bundle_store
            .begin_pending_write(&fixture.id, StatusWrite::Kept)
            .expect("begin");
        fixture
            .tasks
            .bundle_store
            .publish_pending_envelope(&mut write, &fixture.id, &fixture.later_envelope(1))
            .expect("publish");
        std::mem::forget(write);
    }
    // Something else replaced `task.yaml` before the journal was settled.
    publish_envelope(
        &fixture.dir.join(orbit_types::task::TASK_ENVELOPE_FILE_NAME),
        &fixture.later_envelope(7),
    )
    .expect("replace the envelope");
    let journal_before = std::fs::read(fixture.dir.join(PENDING_WRITE_FILE_NAME)).expect("read");

    let refused = fixture.settle().expect_err("an unknown outcome is refused");
    assert!(
        refused.to_string().contains("cannot be settled"),
        "{refused}"
    );
    assert!(
        read_bundle_at(&fixture.dir).is_err(),
        "readers refuse it too"
    );
    assert_eq!(
        std::fs::read(fixture.dir.join(PENDING_WRITE_FILE_NAME)).expect("read"),
        journal_before,
        "the journal is kept as found"
    );
    assert_eq!(
        outcomes(&fixture.steps()),
        vec![(1, AuditStepOutcome::Prepared)],
        "no receipt is guessed"
    );
}

#[test]
fn a_call_with_a_step_awaiting_its_receipt_is_not_pruned() {
    let fixture = Fixture::new();
    {
        let _call = AuditStepScope::record_for(CALL);
        let write = fixture
            .tasks
            .bundle_store
            .begin_pending_write(&fixture.id, StatusWrite::Kept)
            .expect("begin");
        std::mem::forget(write);
    }
    // The call ended with an error row while its bundle step had no receipt.
    {
        let _bookkeeping = AuditStepScope::paused();
        fixture
            .host
            .write(|tx| {
                tx.audit_event().insert(&final_row(CALL))?;
                tx.audit_reservation().consume(CALL)
            })
            .expect("final row");
    }
    let future = chrono::Utc::now() + chrono::Duration::days(1);
    let pruned = fixture
        .host
        .write(|tx| tx.audit_event().prune(&future))
        .expect("prune");
    assert_eq!(pruned, 0, "the row stays while its step is unsettled");
    assert_eq!(fixture.steps().len(), 1);

    fixture.settle().expect("settle");
    let pruned = fixture
        .host
        .write(|tx| tx.audit_event().prune(&future))
        .expect("prune");
    assert_eq!(pruned, 1, "once settled, the row and its steps go together");
    assert!(fixture.steps().is_empty());
    drop(fixture.temp);
}

#[test]
fn an_artifact_put_records_its_manifest_and_its_envelope_as_two_steps() {
    let fixture = Fixture::new();
    let updated_before = read_envelope_at(&fixture.dir).expect("envelope").updated_at;
    let _call = AuditStepScope::record_for(CALL);
    fixture.put_artifact("notes.txt", "first").expect("put");

    let steps = fixture.steps();
    assert_eq!(
        outcomes(&steps),
        vec![
            (1, AuditStepOutcome::Committed),
            (2, AuditStepOutcome::Committed)
        ],
        "the manifest's publish and the envelope's are each a step with its receipt"
    );
    assert_ne!(steps[0].code_path, steps[1].code_path, "{steps:?}");
    let generation = steps[0].generation.expect("a generation");
    assert_eq!(steps[1].generation, Some(generation + 1));
    assert!(!fixture.journal());
    assert_eq!(fixture.manifest().expect("manifest").files.len(), 1);
    assert!(read_envelope_at(&fixture.dir).expect("envelope").updated_at > updated_before);
}

#[test]
fn an_envelope_failure_after_the_manifest_leaves_the_artifact_committed_and_shown() {
    let fixture = Fixture::new();
    let envelope_before = read_envelope_at(&fixture.dir).expect("envelope");
    let _call = AuditStepScope::record_for(CALL);
    // The host store refuses the call's second step: the envelope write
    // after the manifest cannot begin.
    fixture
        .host
        .write(|tx| {
            tx.connection()
                .execute_batch(
                    "CREATE TRIGGER refuse_second_step BEFORE INSERT ON audit_steps
                     WHEN NEW.step >= 2
                     BEGIN SELECT RAISE(ABORT, 'host store down'); END;",
                )
                .map_err(sqlite_store_error)
        })
        .expect("install the failing step trigger");
    fixture
        .put_artifact("notes.txt", "kept")
        .expect_err("the envelope write fails");
    assert_eq!(
        outcomes(&fixture.steps()),
        vec![(1, AuditStepOutcome::Committed)],
        "the manifest step stays committed"
    );
    assert_eq!(
        fixture
            .manifest()
            .expect("a reader sees the artifact")
            .files[0]
            .path,
        "notes.txt"
    );
    assert_eq!(
        read_envelope_at(&fixture.dir).expect("envelope"),
        envelope_before
    );
    assert!(!fixture.journal());
    fixture
        .host
        .write(|tx| {
            tx.connection()
                .execute_batch("DROP TRIGGER refuse_second_step")
                .map_err(sqlite_store_error)
        })
        .expect("remove the failing step trigger");

    // A later write that rolls back leaves the committed manifest alone.
    let manifest = fixture.manifest().expect("manifest");
    let write = fixture
        .tasks
        .bundle_store
        .begin_pending_write(&fixture.id, StatusWrite::Kept)
        .expect("begin");
    fixture.append_comment("rolled back");
    drop(write);
    assert_eq!(fixture.manifest().expect("manifest"), manifest);
    assert_eq!(
        outcomes(&fixture.steps()),
        vec![
            (1, AuditStepOutcome::Committed),
            (2, AuditStepOutcome::Aborted)
        ]
    );
}

#[test]
fn an_interrupted_manifest_write_is_decided_by_the_manifest() {
    let fixture = Fixture::new();
    fixture.put_artifact("notes.txt", "first").expect("put");
    let first = fixture.manifest().expect("manifest");
    let _call = AuditStepScope::record_for(CALL);

    // Interrupted before its publish: readers see the manifest before it,
    // and the next writer rolls it back.
    let write = fixture
        .tasks
        .bundle_store
        .begin_manifest_write(&fixture.id)
        .expect("begin");
    std::mem::forget(write);
    assert_eq!(fixture.manifest().expect("manifest"), first);
    read_bundle_at(&fixture.dir).expect("a full read shows the pre-image");
    fixture.settle().expect("settle");
    assert!(!fixture.journal());
    assert_eq!(
        outcomes(&fixture.steps()),
        vec![(1, AuditStepOutcome::Aborted)]
    );

    // Interrupted after its publish, before its receipt.
    let second = reattributed(&first, "second");
    let mut write = fixture
        .tasks
        .bundle_store
        .begin_manifest_write(&fixture.id)
        .expect("begin");
    write.publish_manifest(&second).expect("publish");
    std::mem::forget(write);
    let refused = fixture
        .manifest()
        .expect_err("a publication that may not be durable is not shown");
    assert!(
        refused.to_string().contains("recovery required"),
        "{refused}"
    );
    assert!(read_bundle_at(&fixture.dir).is_err(), "nor by a full read");
    fixture
        .tasks
        .bundle_store
        .read_envelope(&fixture.id)
        .expect("the envelope, which the write left alone, is still readable");
    fixture.settle().expect("settle");
    assert_eq!(fixture.manifest().expect("manifest"), second);
    assert_eq!(
        outcomes(&fixture.steps()),
        vec![
            (1, AuditStepOutcome::Aborted),
            (2, AuditStepOutcome::Committed)
        ]
    );

    // A manifest neither image the journal recorded is unknown.
    let mut write = fixture
        .tasks
        .bundle_store
        .begin_manifest_write(&fixture.id)
        .expect("begin");
    write
        .publish_manifest(&reattributed(&first, "third"))
        .expect("publish");
    std::mem::forget(write);
    let other = serde_yaml::to_string(&reattributed(&first, "someone else")).expect("serialize");
    std::fs::write(
        fixture
            .dir
            .join(TASK_ARTIFACTS_DIR_NAME)
            .join(TASK_ARTIFACT_MANIFEST_FILE_NAME),
        other,
    )
    .expect("replace the manifest");
    let refused = fixture.settle().expect_err("unknown is refused");
    assert!(
        refused.to_string().contains("cannot be settled"),
        "{refused}"
    );
    assert!(fixture.journal(), "the journal is kept as found");
    assert_eq!(
        fixture.steps()[2].outcome,
        AuditStepOutcome::Prepared,
        "no receipt is guessed"
    );
}

#[test]
fn a_deletion_settles_a_leftover_write_before_its_journal_goes() {
    let fixture = Fixture::new();
    {
        let _call = AuditStepScope::record_for(CALL);
        let write = fixture
            .tasks
            .bundle_store
            .begin_pending_write(&fixture.id, StatusWrite::Kept)
            .expect("begin");
        fixture.append_comment("never committed");
        std::mem::forget(write);
    }
    assert!(fixture.tasks.delete_task(&fixture.id).expect("delete"));
    assert!(!fixture.dir.exists());
    assert_eq!(
        outcomes(&fixture.steps()),
        vec![(1, AuditStepOutcome::Aborted)],
        "the write's receipt is stored before the bundle goes"
    );
}

#[test]
fn a_deletion_that_cannot_settle_a_leftover_write_keeps_the_bundle() {
    let fixture = Fixture::new();
    {
        let _call = AuditStepScope::record_for(CALL);
        let mut write = fixture
            .tasks
            .bundle_store
            .begin_pending_write(&fixture.id, StatusWrite::Kept)
            .expect("begin");
        fixture
            .tasks
            .bundle_store
            .publish_pending_envelope(&mut write, &fixture.id, &fixture.later_envelope(1))
            .expect("publish");
        std::mem::forget(write);
    }
    fixture.refuse_receipts();
    fixture
        .tasks
        .delete_task(&fixture.id)
        .expect_err("the receipt cannot be stored");
    assert!(fixture.dir.exists(), "the bundle is kept");
    assert!(fixture.journal(), "with its journal");
    fixture.accept_receipts();
    assert!(fixture.tasks.delete_task(&fixture.id).expect("delete"));
    assert_eq!(
        outcomes(&fixture.steps()),
        vec![(1, AuditStepOutcome::Committed)]
    );
}

#[test]
fn a_bundle_put_back_from_an_older_copy_never_reuses_a_generation() {
    let fixture = Fixture::new();
    let backup = fixture.temp.path().join("backup");
    copy_dir(&fixture.dir, &backup);
    let _call = AuditStepScope::record_for(CALL);
    for _ in 0..2 {
        let mut write = fixture
            .tasks
            .bundle_store
            .begin_pending_write(&fixture.id, StatusWrite::Kept)
            .expect("begin");
        write.finish().expect("finish");
    }
    // A restore puts the older bundle back; the generation lives in the host
    // store, which a restore never replaces.
    std::fs::remove_dir_all(&fixture.dir).expect("remove the bundle");
    copy_dir(&backup, &fixture.dir);
    let mut write = fixture
        .tasks
        .bundle_store
        .begin_pending_write(&fixture.id, StatusWrite::Kept)
        .expect("begin");
    write.finish().expect("finish");
    let generations: Vec<i64> = fixture
        .steps()
        .iter()
        .filter_map(|step| step.generation)
        .collect();
    assert_eq!(generations.len(), 3);
    assert!(
        generations.windows(2).all(|pair| pair[1] > pair[0]),
        "{generations:?}"
    );
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).expect("create the copy");
    for entry in std::fs::read_dir(from).expect("read the bundle") {
        let entry = entry.expect("entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("file type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), &target).expect("copy");
        }
    }
}

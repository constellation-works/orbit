//! Durable commit/recovery protocol for a multi-file task-bundle update.
//!
//! `.pending-write.yaml` is the recovery evidence. It records jsonl lengths,
//! the pre-image envelope digest, and document bodies *before* mutation.
//!
//! 1. Write the pending record (durable).
//! 2. Apply document rewrites and jsonl appends.
//! 3. COMMIT POINT: durable `task.yaml` publish (temp `fsync`, rename, parent
//!    `fsync`). After this, the envelope is the new truth.
//! 4. Remove the pending record (best-effort). A leftover pending file after
//!    a changed envelope digest requires recovery before it can be read.
//!
//! Failure before commit, in-process or on crash: abort restores documents,
//! truncates jsonl to the recorded lengths, and removes pending. The bundle
//! returns to its pre-call state.
//!
//! A journal is evidence, not trusted input: before abort or the read view
//! touches anything, its documents must be exactly the canonical slots and its
//! log lengths must fit the logs on disk. A journal that fails keeps the bundle
//! and the record as found and reports the cause.
//!
//! Failure during abort/recovery: pending remains. The next recover retries.
//! A settled event/envelope mismatch with no pending file is corruption.
//!
//! Every bundle writer must recover before it mutates: [`PendingWriteGuard`]
//! does so on `begin`, and the repository's bundle write lock does so for
//! every writer it admits, including coordinated commits and their replay.

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod drop_fault {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    thread_local! {
        static ABANDON: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    pub(crate) fn set_abandon(bundle_dir: PathBuf) {
        let canonical = std::fs::canonicalize(&bundle_dir).unwrap_or(bundle_dir);
        ABANDON.with(|slot| *slot.borrow_mut() = Some(canonical));
    }

    pub(super) fn take_abandon(bundle_dir: &Path) -> bool {
        let canonical =
            std::fs::canonicalize(bundle_dir).unwrap_or_else(|_| bundle_dir.to_path_buf());
        ABANDON.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_ref().is_some_and(|target| target == &canonical) {
                *slot = None;
                true
            } else {
                false
            }
        })
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) mod finish_checkpoint {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    struct FinishHook {
        target: PathBuf,
        hook: Box<dyn FnOnce()>,
    }

    thread_local! {
        static HOOK: RefCell<Option<FinishHook>> = const { RefCell::new(None) };
    }

    pub(crate) fn set(bundle_dir: PathBuf, hook: impl FnOnce() + 'static) {
        let canonical = std::fs::canonicalize(&bundle_dir).unwrap_or(bundle_dir);
        HOOK.with(|slot| {
            *slot.borrow_mut() = Some(FinishHook {
                target: canonical,
                hook: Box::new(hook),
            });
        });
    }

    pub(super) fn run(bundle_dir: &Path) {
        let canonical =
            std::fs::canonicalize(bundle_dir).unwrap_or_else(|_| bundle_dir.to_path_buf());
        let hook = HOOK.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_ref().is_some_and(|item| item.target == canonical) {
                slot.take().map(|item| item.hook)
            } else {
                None
            }
        });
        if let Some(hook) = hook {
            hook();
        }
    }
}

use orbit_common::OrbitError;
use orbit_common::fs::io::{
    StagedTextFile, atomic_write_text, sync_parent_dir, with_exclusive_file_lock,
};
use orbit_common::security::release::sha256_hex;
use orbit_types::task::{
    TASK_ACCEPTANCE_FILE_NAME, TASK_COMMENTS_FILE_NAME, TASK_DESCRIPTION_FILE_NAME,
    TASK_ENVELOPE_FILE_NAME, TASK_EVENTS_FILE_NAME, TASK_EXECUTION_SUMMARY_FILE_NAME,
    TASK_PLAN_FILE_NAME, TaskEnvelopeV2,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

use super::{
    TaskBundleV2, read_bundle_at, read_required_bytes, read_required_text, scan_jsonl_records,
};
use crate::driver::file::yaml::{serialize_yaml_with, write_yaml_durable_with};

pub(crate) const PENDING_WRITE_FILE_NAME: &str = ".pending-write.yaml";

const PENDING_WRITE_SCHEMA_VERSION: u32 = 1;

const DOCUMENT_FILES: [&str; 4] = [
    TASK_DESCRIPTION_FILE_NAME,
    TASK_ACCEPTANCE_FILE_NAME,
    TASK_PLAN_FILE_NAME,
    TASK_EXECUTION_SUMMARY_FILE_NAME,
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct PendingWrite {
    schema_version: u32,
    events_len: u64,
    comments_len: u64,
    envelope_sha256: String,
    documents: BTreeMap<String, String>,
}

pub(crate) struct PendingWriteGuard {
    bundle_dir: PathBuf,
    pending: PendingWrite,
    committed: bool,
}

impl PendingWriteGuard {
    pub(crate) fn begin(bundle_dir: &Path) -> Result<Self, OrbitError> {
        recover_pending_write(bundle_dir)?;
        let pending = snapshot_pending(bundle_dir)?;
        write_pending(bundle_dir, &pending)?;
        Ok(Self {
            bundle_dir: bundle_dir.to_path_buf(),
            pending,
            committed: false,
        })
    }

    /// Envelope publish is the commit point. Abort will not run after this.
    pub(crate) fn commit(&mut self) {
        self.committed = true;
    }

    pub(crate) fn finish(&mut self) {
        self.commit();
        #[cfg(any(test, feature = "test-support"))]
        finish_checkpoint::run(&self.bundle_dir);
        self.remove_pending();
    }

    pub(crate) fn remove_pending(&self) {
        if let Err(error) = remove_pending_file(&self.bundle_dir) {
            orbit_common::tracing::warn!(
                target: "orbit.store.task_bundle_v2",
                bundle_dir = %self.bundle_dir.display(),
                error = %error,
                "failed to remove pending-write record after commit",
            );
        }
    }
}

impl Drop for PendingWriteGuard {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        #[cfg(any(test, feature = "test-support"))]
        if drop_fault::take_abandon(&self.bundle_dir) {
            return;
        }
        // A failed parent sync can follow a successful rename. Never compensate
        // an envelope that has already changed; leave the journal for recovery.
        let result = match envelope_sha256(&self.bundle_dir) {
            Ok(current) if current == self.pending.envelope_sha256 => {
                abort_pending(&self.bundle_dir, &self.pending)
            }
            Ok(_) => return,
            Err(error) => Err(error),
        };
        if let Err(error) = result {
            orbit_common::tracing::warn!(
                target: "orbit.store.task_bundle_v2",
                bundle_dir = %self.bundle_dir.display(),
                error = %error,
                "failed to settle bundle write; pending-write record retained",
            );
        }
    }
}

/// Result of checking `.pending-write.yaml` against the current `task.yaml`.
pub(crate) enum EnvelopeSettlement {
    /// Either no pending write exists or `task.yaml` still matches its
    /// pre-image digest.
    Settled,
    /// `.pending-write.yaml` exists beside a changed `task.yaml`, so a reader
    /// without an active writer must require recovery.
    RecoveryRequired(OrbitError),
}

enum PendingWriteInspection {
    None,
    PreImage(PendingWrite),
    ChangedEnvelope,
}

/// Recover a leftover pending write under the bundle lock, then read.
pub(crate) fn recover_pending_bundle_at(bundle_dir: &Path) -> Result<TaskBundleV2, OrbitError> {
    with_exclusive_file_lock(
        &crate::driver::file::task_bundle::bundle_lock_target(bundle_dir),
        "task artifact v2",
        || {
            recover_pending_write(bundle_dir)?;
            read_bundle_at(bundle_dir)
        },
    )
}

pub(crate) fn recover_pending_write(bundle_dir: &Path) -> Result<(), OrbitError> {
    let Some(pending) = read_pending(bundle_dir)? else {
        return Ok(());
    };
    let current = envelope_sha256(bundle_dir)?;
    if current == pending.envelope_sha256 {
        abort_pending(bundle_dir, &pending)?;
    } else {
        // The original rename may have returned a sync error. Make the new
        // envelope durable before discarding its recovery record.
        let dir =
            File::open(bundle_dir).map_err(|err| OrbitError::from_write_io(bundle_dir, err))?;
        sync_parent_dir(&dir).map_err(|err| OrbitError::from_write_io(bundle_dir, err))?;
        remove_pending_file(bundle_dir)?;
    }
    Ok(())
}

fn inspect_pending_write(bundle_dir: &Path) -> Result<PendingWriteInspection, OrbitError> {
    let Some(pending) = read_pending(bundle_dir)? else {
        return Ok(PendingWriteInspection::None);
    };
    if envelope_sha256(bundle_dir)? != pending.envelope_sha256 {
        return Ok(PendingWriteInspection::ChangedEnvelope);
    }
    Ok(PendingWriteInspection::PreImage(pending))
}

fn pending_write_recovery_error(bundle_dir: &Path) -> OrbitError {
    OrbitError::Store(format!(
        "pending-write recovery required for {} before reading the changed envelope",
        bundle_dir.display()
    ))
}

/// Active pending-write record whose pre-image envelope still matches disk.
fn active_pending_write(bundle_dir: &Path) -> Result<Option<PendingWrite>, OrbitError> {
    match inspect_pending_write(bundle_dir)? {
        PendingWriteInspection::None => Ok(None),
        PendingWriteInspection::PreImage(pending) => Ok(Some(pending)),
        PendingWriteInspection::ChangedEnvelope => Err(pending_write_recovery_error(bundle_dir)),
    }
}

/// Check whether `bundle_dir`'s `.pending-write.yaml` leaves `task.yaml`
/// readable or requires recovery before exposing the changed envelope.
pub(crate) fn check_envelope_pending_write(
    bundle_dir: &Path,
) -> Result<EnvelopeSettlement, OrbitError> {
    match inspect_pending_write(bundle_dir)? {
        PendingWriteInspection::None | PendingWriteInspection::PreImage(_) => {
            Ok(EnvelopeSettlement::Settled)
        }
        PendingWriteInspection::ChangedEnvelope => Ok(EnvelopeSettlement::RecoveryRequired(
            pending_write_recovery_error(bundle_dir),
        )),
    }
}

/// Committed `events.jsonl` prefix length whenever a pending record exists.
/// The prefix remains safe even after envelope publication or a failed sync.
pub(crate) fn pending_committed_events_len(bundle_dir: &Path) -> Result<Option<u64>, OrbitError> {
    Ok(read_pending(bundle_dir)?.map(|pending| pending.events_len))
}

/// Read and validate the committed `events.jsonl` prefix recorded by an active
/// pending write.
pub(crate) fn read_pending_events_prefix(
    bundle_dir: &Path,
    events_len: u64,
) -> Result<Vec<orbit_types::task::TaskEventRowV2>, OrbitError> {
    let path = bundle_dir.join(TASK_EVENTS_FILE_NAME);
    let raw = read_required_bytes(&path)?;
    let len = usize::try_from(events_len).map_err(|_| {
        OrbitError::Store(format!(
            "events prefix length overflow at {}",
            path.display()
        ))
    })?;
    if raw.len() < len {
        return Err(OrbitError::Store(format!(
            "truncated task events log at {}: expected at least {} bytes, found {}",
            path.display(),
            len,
            raw.len()
        )));
    }
    super::jsonl::parse_task_events(&path, &raw[..len])
}

/// In-memory abort view of an incomplete pending write so listing does not
/// fail-fast. Persistence is [`recover_pending_write`].
pub(crate) fn apply_pending_read_view(
    bundle_dir: &Path,
    bundle: &mut TaskBundleV2,
) -> Result<(), OrbitError> {
    let Some(pending) = active_pending_write(bundle_dir)? else {
        return Ok(());
    };
    validate_log_bounds(bundle_dir, &pending)?;
    bundle.events = read_jsonl_prefix(&bundle_dir.join(TASK_EVENTS_FILE_NAME), pending.events_len)?;
    bundle.comments = read_jsonl_prefix(
        &bundle_dir.join(TASK_COMMENTS_FILE_NAME),
        pending.comments_len,
    )?;
    if let Some(value) = pending.documents.get(TASK_DESCRIPTION_FILE_NAME) {
        bundle.description = value.clone();
    }
    if let Some(value) = pending.documents.get(TASK_ACCEPTANCE_FILE_NAME) {
        bundle.acceptance = value.clone();
    }
    if let Some(value) = pending.documents.get(TASK_PLAN_FILE_NAME) {
        bundle.plan = value.clone();
    }
    if let Some(value) = pending.documents.get(TASK_EXECUTION_SUMMARY_FILE_NAME) {
        bundle.execution_summary = value.clone();
    }
    Ok(())
}

pub(crate) fn publish_envelope(path: &Path, envelope: &TaskEnvelopeV2) -> Result<(), OrbitError> {
    let yaml = serialize_yaml_with(envelope, |err| OrbitError::Store(err.to_string()))?;
    let mut staged =
        StagedTextFile::new(path, &yaml).map_err(|err| OrbitError::from_write_io(path, err))?;
    staged
        .commit()
        .map_err(|err| OrbitError::from_write_io(path, err))
}

fn snapshot_pending(bundle_dir: &Path) -> Result<PendingWrite, OrbitError> {
    let mut documents = BTreeMap::new();
    for name in DOCUMENT_FILES {
        documents.insert(
            name.to_string(),
            read_required_text(&bundle_dir.join(name))?,
        );
    }
    Ok(PendingWrite {
        schema_version: PENDING_WRITE_SCHEMA_VERSION,
        events_len: super::jsonl::jsonl_valid_prefix_len(&bundle_dir.join(TASK_EVENTS_FILE_NAME))?,
        comments_len: super::jsonl::jsonl_valid_prefix_len(
            &bundle_dir.join(TASK_COMMENTS_FILE_NAME),
        )?,
        envelope_sha256: envelope_sha256(bundle_dir)?,
        documents,
    })
}

fn write_pending(bundle_dir: &Path, pending: &PendingWrite) -> Result<(), OrbitError> {
    write_yaml_durable_with(&pending_path(bundle_dir), pending, |err| {
        OrbitError::Store(err.to_string())
    })
}

/// Whether an incomplete multi-file write is recorded for this bundle. Its
/// documents are then not the ones a reader should see; only the full read
/// applies the recorded view. An unanswerable probe counts as pending.
pub(crate) fn has_pending_write(bundle_dir: &Path) -> bool {
    pending_path(bundle_dir).try_exists().unwrap_or(true)
}

fn read_pending(bundle_dir: &Path) -> Result<Option<PendingWrite>, OrbitError> {
    let path = pending_path(bundle_dir);
    match super::read_bundle_file_string(&path) {
        Ok(raw) => {
            let pending: PendingWrite = serde_yaml::from_str(&raw).map_err(|err| {
                OrbitError::Store(format!(
                    "invalid pending-write record at {}: {err}",
                    path.display()
                ))
            })?;
            if pending.schema_version != PENDING_WRITE_SCHEMA_VERSION {
                return Err(OrbitError::Store(format!(
                    "unsupported pending-write schema {} at {}",
                    pending.schema_version,
                    path.display()
                )));
            }
            validate_document_inventory(&path, &pending)?;
            Ok(Some(pending))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(OrbitError::from_write_io(&path, err)),
    }
}

/// Refuse a journal whose documents are not exactly the four canonical slots.
///
/// Abort writes each stored key as a path under the bundle, so an unknown key
/// would name an arbitrary file and a missing one would leave a slot
/// unrestored. The journal stays on disk as evidence.
fn validate_document_inventory(path: &Path, pending: &PendingWrite) -> Result<(), OrbitError> {
    if let Some(unknown) = pending
        .documents
        .keys()
        .find(|name| !DOCUMENT_FILES.contains(&name.as_str()))
    {
        return Err(OrbitError::Store(format!(
            "invalid pending-write record at {}: unknown document '{unknown}'; the record is \
             preserved and the bundle is unchanged",
            path.display()
        )));
    }
    if let Some(missing) = DOCUMENT_FILES
        .iter()
        .find(|name| !pending.documents.contains_key(**name))
    {
        return Err(OrbitError::Store(format!(
            "invalid pending-write record at {}: missing document '{missing}'; the record is \
             preserved and the bundle is unchanged",
            path.display()
        )));
    }
    Ok(())
}

/// Refuse a journal whose log lengths the current logs cannot honor.
///
/// A recorded length past the end of its file would extend the log on abort,
/// and one inside a record would leave a cut row. Both mean the journal does
/// not describe these files, so nothing is restored or truncated.
fn validate_log_bounds(bundle_dir: &Path, pending: &PendingWrite) -> Result<(), OrbitError> {
    validate_log_bound(
        &bundle_dir.join(TASK_EVENTS_FILE_NAME),
        pending.events_len,
        "pending-write record",
    )?;
    validate_log_bound(
        &bundle_dir.join(TASK_COMMENTS_FILE_NAME),
        pending.comments_len,
        "pending-write record",
    )
}

pub(crate) fn validate_log_bound(path: &Path, len: u64, record: &str) -> Result<(), OrbitError> {
    let actual = existing_file_len(path)?;
    let invalid = |reason: String| {
        OrbitError::Store(format!(
            "invalid {record} for {}: {reason}; the record is preserved and the \
             bundle is unchanged",
            path.display()
        ))
    };
    if len > actual {
        return Err(invalid(format!(
            "recorded length {len} is past the {actual} bytes on disk"
        )));
    }
    // A torn tail is allowed after the recorded prefix, but the prefix itself
    // must end at a row boundary, including when it reaches EOF.
    if len > 0 {
        use std::io::{Read, Seek, SeekFrom};
        let mut options = OpenOptions::new();
        options.read(true);
        let mut file = super::open_bundle_file_no_follow(path, &mut options)
            .map_err(|err| OrbitError::from_write_io(path, err))?;
        file.seek(SeekFrom::Start(len - 1))
            .map_err(|err| OrbitError::from_write_io(path, err))?;
        let mut last = [0u8; 1];
        file.read_exact(&mut last)
            .map_err(|err| OrbitError::from_write_io(path, err))?;
        if last[0] != b'\n' {
            return Err(invalid(format!("recorded length {len} does not end a row")));
        }
    }
    Ok(())
}

fn abort_pending(bundle_dir: &Path, pending: &PendingWrite) -> Result<(), OrbitError> {
    validate_log_bounds(bundle_dir, pending)?;
    truncate_jsonl_file(&bundle_dir.join(TASK_EVENTS_FILE_NAME), pending.events_len)?;
    truncate_jsonl_file(
        &bundle_dir.join(TASK_COMMENTS_FILE_NAME),
        pending.comments_len,
    )?;
    for (name, content) in &pending.documents {
        let path = bundle_dir.join(name);
        atomic_write_text(&path, content).map_err(|err| OrbitError::from_write_io(&path, err))?;
    }
    remove_pending_file(bundle_dir)
}

fn remove_pending_file(bundle_dir: &Path) -> Result<(), OrbitError> {
    let raw_path = pending_path(bundle_dir);
    let path = match super::validated_bundle_file_path(&raw_path) {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(OrbitError::from_write_io(&raw_path, err)),
    };
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(OrbitError::from_write_io(&path, err)),
    }
}

fn pending_path(bundle_dir: &Path) -> PathBuf {
    bundle_dir.join(PENDING_WRITE_FILE_NAME)
}

fn envelope_sha256(bundle_dir: &Path) -> Result<String, OrbitError> {
    let path = bundle_dir.join(TASK_ENVELOPE_FILE_NAME);
    let bytes = super::read_bundle_file_bytes(&path)
        .map_err(|err| OrbitError::from_write_io(&path, err))?;
    Ok(sha256_hex(&bytes))
}

fn existing_file_len(path: &Path) -> Result<u64, OrbitError> {
    match fs::metadata(path) {
        Ok(metadata) => Ok(metadata.len()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(err) => Err(OrbitError::from_write_io(path, err)),
    }
}

/// Cut a JSONL sidecar back to a recorded length.
///
/// Both recovery paths use it: the pending-write abort restores a bundle's
/// pre-call state, and the commit-boundary replay drops any partial tail
/// before re-appending its intent rows.
pub(crate) fn truncate_jsonl_file(path: &Path, len: u64) -> Result<(), OrbitError> {
    let mut options = OpenOptions::new();
    options.write(true);
    match super::open_bundle_file_no_follow(path, &mut options) {
        Ok(file) => {
            let actual = file
                .metadata()
                .map_err(|err| OrbitError::from_write_io(path, err))?
                .len();
            // Already at that length: nothing to cut, and the next append's
            // sync covers the file's length anyway.
            if actual == len {
                return Ok(());
            }
            // `set_len` would zero-extend a shorter log to an unverified length.
            if actual < len {
                return Err(OrbitError::Store(format!(
                    "cannot roll back {} to {len} bytes: it holds only {actual}",
                    path.display()
                )));
            }
            file.set_len(len)
                .map_err(|err| OrbitError::from_write_io(path, err))?;
            orbit_common::fs::io::sync_file(&file)
                .map_err(|err| OrbitError::from_write_io(path, err))?;
            Ok(())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound && len == 0 => Ok(()),
        Err(err) => Err(OrbitError::from_write_io(path, err)),
    }
}

fn read_jsonl_prefix<T: serde::de::DeserializeOwned>(
    path: &Path,
    len: u64,
) -> Result<Vec<T>, OrbitError> {
    let raw = read_required_bytes(path)?;
    let end = (len as usize).min(raw.len());
    scan_jsonl_records(path, &raw[..end])
}

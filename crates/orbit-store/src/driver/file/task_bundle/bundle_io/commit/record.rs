//! On-disk `.pending-write.yaml` record, persistence helpers, and validators.

use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_types::task::{
    TASK_ACCEPTANCE_FILE_NAME, TASK_ARTIFACT_MANIFEST_FILE_NAME, TASK_ARTIFACTS_DIR_NAME,
    TASK_COMMENTS_FILE_NAME, TASK_DESCRIPTION_FILE_NAME, TASK_ENVELOPE_FILE_NAME,
    TASK_EVENTS_FILE_NAME, TASK_EXECUTION_SUMMARY_FILE_NAME, TASK_PLAN_FILE_NAME,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};

use crate::contract::AuditStepRef;
use crate::driver::file::task_bundle::bundle_io::{self, jsonl};
use crate::driver::file::yaml::write_yaml_durable_with;

pub(crate) const PENDING_WRITE_FILE_NAME: &str = ".pending-write.yaml";

const PENDING_WRITE_SCHEMA_VERSION: u32 = 2;

/// A record an older binary left: no identity and no phase. It is settled by
/// that binary's rule, a changed envelope meaning committed, and has no
/// receipt to store.
const LEGACY_PENDING_WRITE_SCHEMA_VERSION: u32 = 1;

const DOCUMENT_FILES: [&str; 4] = [
    TASK_DESCRIPTION_FILE_NAME,
    TASK_ACCEPTANCE_FILE_NAME,
    TASK_PLAN_FILE_NAME,
    TASK_EXECUTION_SUMMARY_FILE_NAME,
];

/// The file whose publication commits a write.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum CommitFile {
    #[default]
    Envelope,
    /// An artifact write: its blobs are written first and the manifest that
    /// names them is published last.
    ArtifactManifest,
}

impl CommitFile {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Envelope => TASK_ENVELOPE_FILE_NAME,
            Self::ArtifactManifest => "the artifact manifest",
        }
    }

    pub(super) fn path(self, bundle_dir: &Path) -> PathBuf {
        match self {
            Self::Envelope => bundle_dir.join(TASK_ENVELOPE_FILE_NAME),
            Self::ArtifactManifest => bundle_dir
                .join(TASK_ARTIFACTS_DIR_NAME)
                .join(TASK_ARTIFACT_MANIFEST_FILE_NAME),
        }
    }

    /// The digest of this file in `bundle_dir` now; `None` when it does not
    /// exist, which only a manifest may.
    pub(super) fn sha256(self, bundle_dir: &Path) -> Result<Option<String>, OrbitError> {
        let path = self.path(bundle_dir);
        match bundle_io::read_bundle_file_bytes(&path) {
            Ok(bytes) => Ok(Some(sha256_hex(&bytes))),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound && self != Self::Envelope => {
                Ok(None)
            }
            Err(err) => Err(OrbitError::from_write_io(&path, err)),
        }
    }
}

/// Where a pending write stands on disk.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum PendingPhase {
    /// Begun: committed only if the commit file now holds the recorded
    /// after-image.
    #[default]
    Prepared,
    /// Durably committed by the record itself, for a write that left its
    /// commit file unchanged.
    Committed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct PendingWrite {
    schema_version: u32,
    pub(super) events_len: u64,
    pub(super) comments_len: u64,
    envelope_sha256: String,
    pub(super) documents: BTreeMap<String, String>,
    /// The task written. Absent only in a legacy record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) target: Option<String>,
    /// The write's generation among the bundle's writes; 0 in a legacy
    /// record.
    #[serde(default)]
    pub(super) generation: i64,
    /// The call whose step this write is, when one was reserved in the host
    /// store; `step` is set exactly when this is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) execution_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) step: Option<i64>,
    #[serde(default)]
    pub(super) phase: PendingPhase,
    #[serde(default)]
    pub(super) commit_file: CommitFile,
    /// The manifest's digest before an artifact write; absent when there was
    /// none, and for any other write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) manifest_sha256: Option<String>,
    /// The digest of the commit file this write publishes, recorded before the
    /// publish.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) published_sha256: Option<String>,
}

impl PendingWrite {
    pub(super) fn is_legacy(&self) -> bool {
        self.schema_version == LEGACY_PENDING_WRITE_SCHEMA_VERSION
    }

    pub(super) fn step_ref(&self) -> Option<AuditStepRef> {
        Some(AuditStepRef {
            execution_id: self.execution_id.clone()?,
            step: self.step?,
        })
    }

    /// Decide the write from the record and its commit file now in
    /// `bundle_dir`.
    pub(super) fn decide(&self, bundle_dir: &Path) -> Result<Verdict, OrbitError> {
        Ok(self.verdict(self.commit_file.sha256(bundle_dir)?.as_deref()))
    }

    /// The commit file's digest before the write.
    fn before_sha256(&self) -> Option<&str> {
        match self.commit_file {
            CommitFile::Envelope => Some(&self.envelope_sha256),
            CommitFile::ArtifactManifest => self.manifest_sha256.as_deref(),
        }
    }

    /// Decide the write from the record and `current`, its commit file's
    /// digest now.
    fn verdict(&self, current: Option<&str>) -> Verdict {
        if self.is_legacy() {
            return if current == self.before_sha256() {
                Verdict::NotCommitted
            } else {
                Verdict::Committed
            };
        }
        if self.phase == PendingPhase::Committed {
            return Verdict::Committed;
        }
        if current == self.before_sha256() {
            return Verdict::NotCommitted;
        }
        if current.is_some() && current == self.published_sha256.as_deref() {
            return Verdict::Committed;
        }
        Verdict::Unknown
    }
}

/// What a pending record says about its write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Verdict {
    Committed,
    NotCommitted,
    /// The commit file is neither image the record knows.
    Unknown,
}

pub(super) fn snapshot_pending(bundle_dir: &Path) -> Result<PendingWrite, OrbitError> {
    let mut documents = BTreeMap::new();
    for name in DOCUMENT_FILES {
        documents.insert(
            name.to_string(),
            bundle_io::read_required_text(&bundle_dir.join(name))?,
        );
    }
    Ok(PendingWrite {
        schema_version: PENDING_WRITE_SCHEMA_VERSION,
        events_len: jsonl::jsonl_valid_prefix_len(&bundle_dir.join(TASK_EVENTS_FILE_NAME))?,
        comments_len: jsonl::jsonl_valid_prefix_len(&bundle_dir.join(TASK_COMMENTS_FILE_NAME))?,
        envelope_sha256: envelope_sha256(bundle_dir)?,
        documents,
        target: None,
        generation: 0,
        execution_id: None,
        step: None,
        phase: PendingPhase::Prepared,
        commit_file: CommitFile::Envelope,
        manifest_sha256: None,
        published_sha256: None,
    })
}

pub(super) fn write_pending(bundle_dir: &Path, pending: &PendingWrite) -> Result<(), OrbitError> {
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

pub(super) fn read_pending(bundle_dir: &Path) -> Result<Option<PendingWrite>, OrbitError> {
    let path = pending_path(bundle_dir);
    match bundle_io::read_bundle_file_string(&path) {
        Ok(raw) => {
            let pending: PendingWrite = serde_yaml::from_str(&raw).map_err(|err| {
                OrbitError::Store(format!(
                    "invalid pending-write record at {}: {err}",
                    path.display()
                ))
            })?;
            if pending.schema_version != PENDING_WRITE_SCHEMA_VERSION && !pending.is_legacy() {
                return Err(OrbitError::Store(format!(
                    "unsupported pending-write schema {} at {}",
                    pending.schema_version,
                    path.display()
                )));
            }
            validate_document_inventory(&path, &pending)?;
            validate_write_identity(&path, &pending)?;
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

/// Refuse a journal whose identity is incomplete: a current record names
/// its task and a positive generation, and holds a step exactly when it
/// names its call. A legacy record holds no identity at all.
fn validate_write_identity(path: &Path, pending: &PendingWrite) -> Result<(), OrbitError> {
    let complete = if pending.is_legacy() {
        pending.target.is_none()
            && pending.generation == 0
            && pending.execution_id.is_none()
            && pending.step.is_none()
            && pending.phase == PendingPhase::Prepared
            && pending.commit_file == CommitFile::Envelope
            && pending.manifest_sha256.is_none()
            && pending.published_sha256.is_none()
    } else {
        pending.target.is_some()
            && pending.generation > 0
            && pending.execution_id.is_some() == pending.step.is_some()
            && (pending.commit_file == CommitFile::ArtifactManifest
                || pending.manifest_sha256.is_none())
    };
    if complete {
        return Ok(());
    }
    Err(OrbitError::Store(format!(
        "invalid pending-write record at {}: its write identity is incomplete; the record is \
         preserved and the bundle is unchanged",
        path.display()
    )))
}

/// Refuse a journal whose log lengths the current logs cannot honor.
///
/// A recorded length past the end of its file would extend the log on abort,
/// and one inside a record would leave a cut row. Both mean the journal does
/// not describe these files, so nothing is restored or truncated.
pub(super) fn validate_log_bounds(
    bundle_dir: &Path,
    pending: &PendingWrite,
) -> Result<(), OrbitError> {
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
        let mut file = bundle_io::open_bundle_file_no_follow(path, &mut options)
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

pub(super) fn remove_pending_file(bundle_dir: &Path) -> Result<(), OrbitError> {
    let raw_path = pending_path(bundle_dir);
    let path = match bundle_io::validated_bundle_file_path(&raw_path) {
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
    let bytes = bundle_io::read_bundle_file_bytes(&path)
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

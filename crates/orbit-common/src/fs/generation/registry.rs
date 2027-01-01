//! Who holds an authority, and whether a generation switch is waiting.
//!
//! Every participant that can write under the authority root registers a
//! record naming its PID, role and start time, and holds an exclusive lock on
//! it for its lifetime. The lock, not the file, is liveness: a record whose
//! lock can be taken belongs to a process that has exited, and admission
//! removes it. A participant withdraws its record only after it has released
//! the generation lock: until then the record stays locked under a releasing
//! name that joiners skip and an updater waits for. Records are advisory —
//! they name blockers and let a newer binary ask live processes to yield —
//! while the generation lock itself still decides who may take exclusive
//! admission.
//!
//! A binary that needs exclusive admission for a breaking migration records a
//! pending switch and holds its lock while it waits. Live participants observe
//! it at their safe points; newcomers of any other identity are refused until
//! it resolves.

use chrono::{DateTime, SecondsFormat, Utc};
use fs2::FileExt;
use orbit_types::identity::lower_hex;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::identity::{Access, CompatibilityIdentity};
use super::paths::validated_generation_root;
use super::refusal;
use crate::fs::io;
use crate::{OrbitError, UpgradeAdmissionRefusalKind};

const PARTICIPANTS_DIR: &str = ".generation-participants";

pub(super) const PENDING_RECORD: &str = ".generation-pending.json";

/// A registration being written, before it is renamed into place.
const STAGED_EXTENSION: &str = "staged";

/// A registration whose owner is releasing the generation lock.
const RELEASING_EXTENSION: &str = "releasing";

/// How long a staged registration may stay unlocked before it is abandoned.
const STAGED_GRACE: Duration = Duration::from_secs(60);

/// How long a pending claim retries past a reader probing the record.
const CLAIM_SETTLE: Duration = Duration::from_millis(20);

/// Records are small JSON; anything larger is not one of ours.
const MAX_RECORD_BYTES: u64 = 16 * 1024;

/// What a participating process is, for blocker reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticipantRole {
    /// A one-shot command.
    Command,
    /// A persistent `orbit mcp serve` process.
    McpServe,
    /// The `orbit mcp listen` TCP listener.
    McpListen,
    /// The `orbit web serve` dashboard.
    Dashboard,
    /// A drain coordinator or pipeline worker.
    Drain,
    /// A scheduler clock tick.
    Clock,
}

impl ParticipantRole {
    /// Whether this process stays up across many operations and so must
    /// yield to a pending switch on its own.
    pub fn is_long_lived(self) -> bool {
        matches!(self, Self::McpServe | Self::Dashboard | Self::Drain)
    }

    /// Whether this process finishes on its own within one operation, so an
    /// updater waits for it instead of refusing.
    pub fn is_short_lived(self) -> bool {
        matches!(self, Self::Command | Self::Clock)
    }
}

impl fmt::Display for ParticipantRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Command => "command",
            Self::McpServe => "mcp serve",
            Self::McpListen => "mcp listen",
            Self::Dashboard => "dashboard",
            Self::Drain => "drain",
            Self::Clock => "clock tick",
        })
    }
}

/// One live participant, as its own record describes it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParticipantRecord {
    /// PID recorded by the participant. The record lock establishes liveness.
    pub pid: u32,
    /// Role reported to an updater deciding how to wait for this participant.
    pub role: ParticipantRole,
    /// When this process image joined the authority. Participants join
    /// before bootstrap, so this is the start of the running image.
    pub started_at: DateTime<Utc>,
    /// Access mode under which the process joined the authority.
    pub access: Access,
    /// SHA-256 of the executable image.
    pub digest: String,
    /// Compatibility identity declared by the running executable.
    pub identity: CompatibilityIdentity,
    /// The resume capability this process hands over with once a candidate
    /// is renamed over its executable; `None` when it cannot hand over.
    /// Builds that predate it read and write records without the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handover: Option<String>,
}

impl fmt::Display for ParticipantRecord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "pid {} ({}, started {})",
            self.pid,
            self.role,
            self.started_at.to_rfc3339_opts(SecondsFormat::Secs, true)
        )
    }
}

/// This process's registration. Dropping it withdraws the record.
pub(super) struct Registration {
    file: File,
    path: PathBuf,
}

impl Registration {
    /// Rename this record to its releasing name, still locked, before its
    /// owner releases the generation lock. Joiners stop counting it as live,
    /// while [`releasing`] still sees it. `false` when the rename failed and
    /// the record stays live.
    pub(super) fn begin_release(&mut self) -> bool {
        let Some(dir) = self.path.parent() else {
            return false;
        };
        let mut name = self.path.clone().into_os_string();
        name.push(format!(".{RELEASING_EXTENSION}"));
        let releasing = PathBuf::from(name);
        if !releasing.starts_with(dir) || std::fs::rename(&self.path, &releasing).is_err() {
            return false;
        }
        self.path = releasing;
        true
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // Unlock before unlinking, so a forked-but-not-exec'd child holding
        // the same description cannot keep a withdrawn record alive.
        let _ = FileExt::unlock(&self.file);
        let _ = std::fs::remove_file(&self.path);
    }
}

/// A generation switch waiting for the live participants to yield.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingSwitch {
    /// The waiting process.
    pub pid: u32,
    /// Role of the requester waiting for exclusive admission.
    pub role: ParticipantRole,
    /// Executable digest of the waiting binary.
    pub digest: String,
    /// The identity it will record once admitted.
    pub target: CompatibilityIdentity,
    /// UTC instant at which the waiter registered the pending switch.
    pub requested_at: DateTime<Utc>,
    /// When the waiter gives up and refuses.
    pub deadline: DateTime<Utc>,
    /// Set by an updater that renames nothing: it asks the long-lived
    /// participants already running `digest` as `target` to hand over to
    /// their own installed executable, so the generation is proven free of
    /// every other holder before it is re-pinned. Builds that predate it read
    /// the record without the field, as a switch to their own identity.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub refresh: bool,
}

// The integration regression observes the lock at the instant the pending
// claim starts dropping. The hook is local to the upgrader thread.
#[cfg(feature = "test-support")]
thread_local! {
    static PENDING_DROP_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::RefCell::new(None) };
}

/// The waiter's hold on the pending record. Dropping it clears the switch.
pub(super) struct PendingClaim {
    file: File,
}

impl Drop for PendingClaim {
    fn drop(&mut self) {
        #[cfg(feature = "test-support")]
        if let Some(hook) = PENDING_DROP_HOOK.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
        let _ = self.file.set_len(0);
        let _ = io::sync_file_data(&self.file);
        let _ = FileExt::unlock(&self.file);
    }
}

struct StagedPending {
    path: PathBuf,
    file: Option<File>,
}

impl Drop for StagedPending {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = FileExt::unlock(&file);
            drop(file);
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// One live participant under an authority root, as one read found it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedParticipant {
    /// The record's file stem, `<pid>-<nonce>`: new for every registration, so
    /// it names one process image and never a recycled pid.
    pub registration: String,
    /// The canonical authority root the record sits in.
    pub authority_root: PathBuf,
    /// What the participant wrote about itself. Only the held lock that put it
    /// here was observed.
    pub record: ParticipantRecord,
}

/// What [`observe_participants`] read under one authority root.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParticipantLookup {
    /// Participants whose record lock was held, oldest image first.
    pub participants: Vec<ObservedParticipant>,
    /// What could not be read. Empty when the lookup is complete; a
    /// participant named here may be live yet absent from `participants`.
    pub unread: Vec<String>,
}

impl ParticipantLookup {
    /// Whether every record under the root was read. Only a complete lookup
    /// can show that a participant is absent.
    pub fn is_complete(&self) -> bool {
        self.unread.is_empty()
    }
}

/// Register `record` under `root`. Call with admission held, shared or
/// exclusive.
///
/// `None` means this process cannot write under the root (a read-only mount,
/// a sandboxed child): it still participates through the generation lock,
/// but cannot be named as a blocker or asked to yield.
/// Records left by processes that exited without withdrawing them (a
/// `process::exit`, a kill) are removed first.
pub(super) fn register(root: &Path, record: &ParticipantRecord) -> Option<Registration> {
    let root = validated_generation_root(root).ok()?;
    let dir = root.join(PARTICIPANTS_DIR);
    // Containment is checked beside each sink in this file, as `open` does in
    // the parent module: code scanning does not credit a check made inside a
    // helper that returns the path.
    if !dir.starts_with(&root) {
        return None;
    }
    io::create_private_dir_all(&dir).ok()?;
    let _ = live_participants(&root, None, true);
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).ok()?;
    let name = format!("{}-{}.json", record.pid, lower_hex(nonce));
    let path = dir.join(&name);
    let staged = dir.join(format!("{name}.{STAGED_EXTENSION}"));
    if !path.starts_with(&dir) || !staged.starts_with(&dir) {
        return None;
    }
    // Concurrent joiners collect records while this one registers, so the
    // record is created, locked and written under a name they skip, and only
    // then renamed into place: no collector sees it unlocked.
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    let mut file = io::open_private_file(&staged, &mut options).ok()?;
    let registered = (|| {
        FileExt::try_lock_exclusive(&file).ok()?;
        let encoded = serde_json::to_vec(record).ok()?;
        file.write_all(&encoded).ok()?;
        io::sync_file_data(&file).ok()?;
        std::fs::rename(&staged, &path).ok()?;
        Some(Registration {
            file: file.try_clone().ok()?,
            path: path.clone(),
        })
    })();
    match registered {
        // Each registration costs a durable write, so how many a process
        // makes is worth seeing when admission is slow.
        Some(_) => tracing::debug!(
            target: "orbit.generation.participant",
            pid = record.pid,
            role = %record.role,
            "registered generation participant"
        ),
        None => {
            let _ = std::fs::remove_file(&staged);
            let _ = std::fs::remove_file(&path);
        }
    }
    registered
}

/// Every live participant under `root` other than `except`. With `collect`,
/// records whose owner has exited are removed, as are staged records a
/// crashed registration left behind.
pub(super) fn live_participants(
    root: &Path,
    except: Option<&Registration>,
    collect: bool,
) -> Vec<ParticipantRecord> {
    let Ok(root) = validated_generation_root(root) else {
        return Vec::new();
    };
    let dir = root.join(PARTICIPANTS_DIR);
    if !dir.starts_with(&root) {
        return Vec::new();
    }
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut live = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.starts_with(&dir) {
            continue;
        }
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("json") => {}
            Some(STAGED_EXTENSION) if collect => {
                collect_abandoned_stage(&path);
                continue;
            }
            Some(RELEASING_EXTENSION) if collect => {
                // Renamed while locked, so an unlocked one has been released.
                if let Ok(file) = io::open_read_only_no_follow(&path)
                    && FileExt::try_lock_shared(&file).is_ok()
                {
                    let _ = FileExt::unlock(&file);
                    let _ = std::fs::remove_file(&path);
                }
                continue;
            }
            _ => continue,
        }
        if except.is_some_and(|own| own.path == path) {
            continue;
        }
        let Ok(mut file) = io::open_read_only_no_follow(&path) else {
            continue;
        };
        if FileExt::try_lock_shared(&file).is_ok() {
            // Nobody holds it: the owner exited without withdrawing it.
            let _ = FileExt::unlock(&file);
            if collect {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        if let Some(record) = read_record::<ParticipantRecord>(&mut file) {
            live.push(record);
        }
    }
    live.sort_by_key(|record| (record.started_at, record.pid));
    live
}

/// The live participants under `root`, for a reader that only reports them.
///
/// A record is live when its lock is held. Nothing is removed, rewritten or
/// locked beyond an instant's shared probe: an abandoned record stays for the
/// next registration to collect. Unlike `live_participants`, a root,
/// directory, record or decode that cannot be read is named in
/// [`ParticipantLookup::unread`] instead of reading as no participant. A root
/// with no participants directory is complete and empty.
pub fn observe_participants(root: &Path) -> ParticipantLookup {
    let mut lookup = ParticipantLookup::default();
    let root = match validated_generation_root(root) {
        Ok(root) => root,
        Err(error) => {
            lookup.unread.push(format!(
                "authority root {} cannot be read: {error}",
                root.display()
            ));
            return lookup;
        }
    };
    let dir = root.join(PARTICIPANTS_DIR);
    if !dir.starts_with(&root) {
        lookup.unread.push(format!(
            "participant records of {} escape the root",
            root.display()
        ));
        return lookup;
    }
    let entries = match std::fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return lookup,
        Err(error) => {
            lookup.unread.push(format!(
                "participant records of {} cannot be listed: {error}",
                root.display()
            ));
            return lookup;
        }
    };
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(error) => {
                lookup.unread.push(format!(
                    "a participant record of {} cannot be listed: {error}",
                    root.display()
                ));
                continue;
            }
        };
        let path = entry.path();
        if !path.starts_with(&dir) || path.extension().and_then(|ext| ext.to_str()) != Some("json")
        {
            continue;
        }
        let Some(registration) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let mut file = match io::open_read_only_no_follow(&path) {
            Ok(file) => file,
            // Withdrawn between the listing and the open.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                lookup.unread.push(format!(
                    "participant record {registration} of {} cannot be opened: {error}",
                    root.display()
                ));
                continue;
            }
        };
        match FileExt::try_lock_shared(&file) {
            Ok(()) => {
                // Nobody holds it: the owner exited without withdrawing it.
                let _ = FileExt::unlock(&file);
                continue;
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(error) => {
                lookup.unread.push(format!(
                    "participant record {registration} of {} cannot be probed: {error}",
                    root.display()
                ));
                continue;
            }
        }
        match read_record::<ParticipantRecord>(&mut file) {
            Some(record) => lookup.participants.push(ObservedParticipant {
                registration: registration.to_string(),
                authority_root: root.clone(),
                record,
            }),
            None => lookup.unread.push(format!(
                "held participant record {registration} of {} cannot be decoded",
                root.display()
            )),
        }
    }
    lookup
        .participants
        .sort_by_key(|found| (found.record.started_at, found.record.pid));
    lookup
}

/// Whether a registered participant is between withdrawing its record from
/// [`live_participants`] and releasing the generation lock: a releasing
/// record its owner still holds.
pub(super) fn releasing(root: &Path) -> bool {
    let Ok(root) = validated_generation_root(root) else {
        return false;
    };
    let dir = root.join(PARTICIPANTS_DIR);
    if !dir.starts_with(&root) {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return false;
    };
    entries.flatten().any(|entry| {
        let path = entry.path();
        path.starts_with(&dir)
            && path.extension().and_then(|ext| ext.to_str()) == Some(RELEASING_EXTENSION)
            && io::open_read_only_no_follow(&path)
                .is_ok_and(|file| FileExt::try_lock_shared(&file).is_err())
    })
}

/// Remove a staged record nobody holds that is too old to be one a live
/// registration created and has yet to lock.
pub(super) fn collect_abandoned_stage(path: &Path) {
    let abandoned = std::fs::symlink_metadata(path)
        .ok()
        .filter(|metadata| metadata.is_file())
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.elapsed().ok())
        .is_some_and(|age| age > STAGED_GRACE);
    if !abandoned {
        return;
    }
    let Ok(file) = io::open_read_only_no_follow(path) else {
        return;
    };
    if FileExt::try_lock_shared(&file).is_ok() {
        let _ = FileExt::unlock(&file);
        let _ = std::fs::remove_file(path);
    }
}

fn read_record<T: for<'de> Deserialize<'de>>(file: &mut File) -> Option<T> {
    if file.metadata().ok()?.len() > MAX_RECORD_BYTES {
        return None;
    }
    let mut raw = String::new();
    file.seek(SeekFrom::Start(0)).ok()?;
    file.read_to_string(&mut raw).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Ensure no live waiter holds `existing` before replacing the pending record.
fn ensure_pending_unheld(existing: &File) -> Result<(), OrbitError> {
    // A `pending_switch` reader holds the record shared briefly; only an
    // exclusive claim that outlasts a short retry belongs to another waiter.
    let settle = std::time::Instant::now() + CLAIM_SETTLE;
    loop {
        match FileExt::try_lock_shared(existing) {
            Ok(()) => {
                let _ = FileExt::unlock(existing);
                return Ok(());
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= settle {
                    return Err(refusal::upgrade_admission_refusal(
                        UpgradeAdmissionRefusalKind::Other,
                        "another generation switch is already pending",
                    ));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(error) => {
                return Err(refusal::upgrade_admission_refusal(
                    UpgradeAdmissionRefusalKind::Other,
                    format!("cannot probe the pending generation switch: {error}"),
                ));
            }
        }
    }
}

/// Record `switch` as pending. Call with exclusive admission held, after
/// [`pending_switch`] found none.
///
/// The record is staged, locked, written, and synced under a private temp name
/// before renaming onto [`PENDING_RECORD`], so a concurrent observer never
/// sees a live lock over an earlier waiter's bytes or a partially written file.
pub(super) fn claim_pending(
    root: &Path,
    switch: &PendingSwitch,
) -> Result<PendingClaim, OrbitError> {
    claim_pending_inner(root, switch, || {})
}

#[cfg(test)]
pub(super) fn claim_pending_pausing(
    root: &Path,
    switch: &PendingSwitch,
    paused: impl FnOnce(),
) -> Result<PendingClaim, OrbitError> {
    claim_pending_inner(root, switch, paused)
}

fn claim_pending_inner(
    root: &Path,
    switch: &PendingSwitch,
    paused: impl FnOnce(),
) -> Result<PendingClaim, OrbitError> {
    let root = validated_generation_root(root)?;
    let path = root.join(PENDING_RECORD);
    if !path.starts_with(&root) {
        return Err(refusal::upgrade_admission_refusal(
            UpgradeAdmissionRefusalKind::Other,
            "pending record path escapes the root",
        ));
    }
    match io::open_read_only_no_follow(&path) {
        Ok(existing) => ensure_pending_unheld(&existing)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(refusal::upgrade_admission_refusal(
                UpgradeAdmissionRefusalKind::Other,
                format!("cannot inspect the pending generation switch: {error}"),
            ));
        }
    }
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).map_err(|error| {
        refusal::upgrade_admission_refusal(
            UpgradeAdmissionRefusalKind::Other,
            format!("cannot record the pending generation switch: {error}"),
        )
    })?;
    let staged_path = root.join(format!(
        "{PENDING_RECORD}.{}-{}.{STAGED_EXTENSION}",
        std::process::id(),
        lower_hex(nonce)
    ));
    if !staged_path.starts_with(&root) {
        return Err(refusal::upgrade_admission_refusal(
            UpgradeAdmissionRefusalKind::Other,
            "pending record path escapes the root",
        ));
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    let file = io::open_private_file(&staged_path, &mut options).map_err(|error| {
        refusal::upgrade_admission_refusal(
            UpgradeAdmissionRefusalKind::Other,
            format!("cannot record the pending generation switch: {error}"),
        )
    })?;
    let mut staged = StagedPending {
        path: staged_path,
        file: Some(file),
    };
    let encoded = serde_json::to_vec(switch).map_err(|error| {
        refusal::upgrade_admission_refusal(UpgradeAdmissionRefusalKind::Other, error)
    })?;
    let Some(file) = staged.file.as_mut() else {
        return Err(refusal::upgrade_admission_refusal(
            UpgradeAdmissionRefusalKind::Other,
            "pending record handle missing",
        ));
    };
    FileExt::try_lock_exclusive(file).map_err(|error| {
        refusal::upgrade_admission_refusal(
            UpgradeAdmissionRefusalKind::Other,
            format!("cannot lock the pending generation switch: {error}"),
        )
    })?;
    file.write_all(&encoded).map_err(|error| {
        refusal::upgrade_admission_refusal(UpgradeAdmissionRefusalKind::Other, error)
    })?;
    io::sync_file_data(file).map_err(|error| {
        refusal::upgrade_admission_refusal(UpgradeAdmissionRefusalKind::Other, error)
    })?;
    // Publish only after the staged record is locked, written, and synced.
    paused();
    std::fs::rename(&staged.path, &path).map_err(|error| {
        refusal::upgrade_admission_refusal(
            UpgradeAdmissionRefusalKind::Other,
            format!("cannot publish the pending generation switch: {error}"),
        )
    })?;
    let Some(file) = staged.file.take() else {
        return Err(refusal::upgrade_admission_refusal(
            UpgradeAdmissionRefusalKind::Other,
            "pending record handle missing",
        ));
    };
    Ok(PendingClaim { file })
}

/// The pending switch under `root`, if a live waiter holds one. A record that
/// cannot be observed reads as none; `observe_pending_switch` tells that apart.
pub fn pending_switch(root: &Path) -> Option<PendingSwitch> {
    observe_pending_switch(root).ok().flatten()
}

/// The pending switch under `root`: `Ok(None)` when no live waiter holds one,
/// and `Err` with why when that cannot be told: the root is not valid, the
/// record cannot be opened, or a waiter holds it but its content cannot be
/// decoded, as while the waiter is still publishing it.
pub(super) fn observe_pending_switch(root: &Path) -> Result<Option<PendingSwitch>, String> {
    let root = validated_generation_root(root).map_err(|error| error.to_string())?;
    let path = root.join(PENDING_RECORD);
    if !path.starts_with(&root) {
        return Err("the pending record path escapes the root".to_string());
    }
    let mut file = match io::open_read_only_no_follow(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("the pending record cannot be opened: {error}")),
    };
    match FileExt::try_lock_shared(&file) {
        Ok(()) => {
            let _ = FileExt::unlock(&file);
            return Ok(None);
        }
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
        Err(error) => return Err(format!("the pending record cannot be probed: {error}")),
    }
    read_record(&mut file).map(Some).ok_or_else(|| {
        "a waiting upgrade holds the pending record but it cannot be read".to_string()
    })
}

/// Set a one-shot callback on this thread before the pending claim is cleared.
#[cfg(feature = "test-support")]
pub fn on_pending_claim_drop(hook: impl FnOnce() + 'static) {
    PENDING_DROP_HOOK.with(|slot| {
        assert!(
            slot.borrow().is_none(),
            "pending claim hook already installed"
        );
        *slot.borrow_mut() = Some(Box::new(hook));
    });
}

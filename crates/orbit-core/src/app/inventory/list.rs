//! Reading the participants of every admission authority.

use chrono::{DateTime, Utc};
use orbit_common::EnvSnapshot;
use orbit_common::fs::generation::{
    Access, ObservedParticipant, ParticipantRole, observe_participants, process_generation,
};
use serde::Serialize;
use std::path::PathBuf;

use crate::runtime::run_input::managed_run_context_from_env;

/// What to list and where.
#[derive(Debug, Clone, Copy)]
pub struct ProcessRequest<'a> {
    /// The authorities to read, each once: what `orbit update` admits against.
    pub roots: &'a [PathBuf],
    /// Why the workspace of the current directory could not be resolved. Its
    /// authority is then unread, so the list is incomplete.
    pub workspace_unresolved: Option<&'a str>,
    /// Also list one-shot commands and clock ticks.
    pub all: bool,
}

/// What a participant's lock showed this read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LockStatus {
    /// Another process held the record's lock while it was read.
    Held,
}

/// Whether a participant runs the executable image of the reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageStatus {
    /// Its recorded digest equals the reader's.
    Same,
    /// Its recorded digest differs from the reader's.
    Other,
    /// The reader could not digest its own executable, so nothing compares.
    Unknown,
}

impl ImageStatus {
    /// Compare a participant's recorded digest with the reader's own.
    pub fn of(recorded: &str, own: Option<&str>) -> Self {
        match own {
            Some(own) if own == recorded => Self::Same,
            Some(_) => Self::Other,
            None => Self::Unknown,
        }
    }
}

/// What the participant's record says about itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Claimed {
    /// Its own pid, meaningful in its own PID namespace.
    pub pid: u32,
    /// Its role.
    pub role: ParticipantRole,
    /// When this process image joined the authority.
    pub started_at: DateTime<Utc>,
    /// The access mode it joined under.
    pub access: Access,
    /// SHA-256 of its executable image.
    pub digest: String,
}

/// What this read confirmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Observed {
    /// The record's lock was held.
    pub lock: LockStatus,
    /// Whether the participant runs the reader's image.
    pub image: ImageStatus,
}

/// One live participant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProcessRow {
    /// The record's `<pid>-<nonce>` name.
    pub registration: String,
    /// The canonical authority root it registered in. A byte that is not
    /// UTF-8 is written as U+FFFD, so the list still serializes.
    #[serde(serialize_with = "serialize_path_lossy")]
    pub authority_root: PathBuf,
    /// What it wrote about itself.
    pub claimed: Claimed,
    /// What this read confirmed.
    pub observed: Observed,
}

/// The live processes, and whether the list can be taken as the whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProcessList {
    /// `false` when something could not be read, or the pids are not host pids.
    pub complete: bool,
    /// Why the list is incomplete.
    pub reasons: Vec<String>,
    /// Live participants, oldest image first.
    pub processes: Vec<ProcessRow>,
}

fn serialize_path_lossy<S: serde::Serializer>(
    path: &std::path::Path,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&path.to_string_lossy())
}

/// Whether `orbit ps` lists a role by default: the processes that stay up.
fn listed_by_default(role: ParticipantRole) -> bool {
    matches!(
        role,
        ParticipantRole::McpServe
            | ParticipantRole::McpListen
            | ParticipantRole::Dashboard
            | ParticipantRole::Drain
    )
}

fn row(found: ObservedParticipant, own_digest: Option<&str>) -> ProcessRow {
    let image = ImageStatus::of(&found.record.digest, own_digest);
    ProcessRow {
        registration: found.registration,
        authority_root: found.authority_root,
        claimed: Claimed {
            pid: found.record.pid,
            role: found.record.role,
            started_at: found.record.started_at,
            access: found.record.access,
            digest: found.record.digest,
        },
        observed: Observed {
            lock: LockStatus::Held,
            image,
        },
    }
}

/// The live participants of every authority in `request.roots`. It never
/// removes or rewrites a record.
///
/// The `orbit ps` process does not join an authority, so it has no record to
/// list.
pub fn list(env: &EnvSnapshot, request: ProcessRequest<'_>) -> ProcessList {
    let own_digest = process_generation(env).ok();
    let mut reasons = Vec::new();
    if let Some(why) = request.workspace_unresolved {
        reasons.push(format!(
            "the workspace of the current directory cannot be resolved, so its authority is unread: {why}"
        ));
    }
    if own_digest.is_none() {
        reasons.push(
            "this executable's digest could not be read, so images are not compared".to_string(),
        );
    }
    if managed_run_context_from_env(env) {
        reasons.push(
            "running inside an Orbit-managed activity: the pids shown are not host process ids"
                .to_string(),
        );
    }
    let mut processes = Vec::new();
    for root in request.roots {
        let lookup = observe_participants(root);
        reasons.extend(lookup.unread);
        processes.extend(
            lookup
                .participants
                .into_iter()
                .filter(|found| request.all || listed_by_default(found.record.role))
                .map(|found| row(found, own_digest)),
        );
    }
    processes.sort_by_key(|row| (row.claimed.started_at, row.claimed.pid));
    ProcessList {
        complete: reasons.is_empty(),
        reasons,
        processes,
    }
}

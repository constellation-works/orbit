//! Durable, per-selector authorization for context targets a task will create.
//!
//! An operator surface that accepts a missing `context_files` selector under
//! `allow_missing_context` records the exact canonical selectors it accepted
//! as one [`CONTEXT_CREATION_AUTHORIZED_EVENT`] history entry, committed in
//! the same task-bundle write as the scope change. The latest entry is the
//! whole grant: a later entry replaces it, so removing a selector from the
//! task's scope revokes its grant and nothing older can revive it.
//!
//! Each grant is bound to the scope it was recorded with
//! ([`ContextCreationGrant::context_files_sha256`]) and to the task's envelope
//! revision via [`crate::task::TaskEnvelopeV2::context_creation_sealed_at`]
//! (falling back to [`ContextCreationGrant::updated_at`] on legacy bundles
//! written before that field existed). Maintained writers carry the envelope
//! seal forward on unrelated writes without re-appending duplicate history
//! entries; a writer that changes a task without maintaining the seal — an
//! older client, or a path that does not maintain it — leaves the grant
//! [`ContextCreationState::Void`], even if the writer later restores the same
//! scope.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use crate::task::{TaskDecision, TaskError, TaskEventRowV2, TaskHistoryEntry};

/// History event whose decision (and compatibility note) is a [`ContextCreationGrant`].
pub const CONTEXT_CREATION_AUTHORIZED_EVENT: &str = "context_creation_authorized";

/// The only grant record version this build reads or writes.
pub const CONTEXT_CREATION_GRANT_VERSION: u32 = 1;

/// Upper bound on selectors one task may hold authorized for creation.
pub const MAX_CONTEXT_CREATION_SELECTORS: usize = 32;

/// The typed grant of one [`CONTEXT_CREATION_AUTHORIZED_EVENT`] history entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextCreationGrant {
    /// [`CONTEXT_CREATION_GRANT_VERSION`].
    pub version: u32,
    /// The task the grant belongs to; a record copied to another task is void.
    pub task_id: String,
    /// Exact canonical selectors authorized for creation, sorted and unique.
    /// Empty records an explicit revocation of every earlier grant.
    pub selectors: Vec<String>,
    /// [`context_files_sha256`] of the scope this grant was recorded with.
    pub context_files_sha256: String,
    /// Unique id of the history event that recorded this grant. Older notes
    /// omit it; maintained writers assign it before persisting a new grant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<String>,
    /// Task envelope revision this grant describes. A writer that changes the
    /// envelope without maintaining grants makes the old grant stale even if
    /// it later restores the same selector list.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<DateTime<Utc>>,
}

impl ContextCreationGrant {
    /// A grant for `selectors`, bound to `context_files`.
    pub fn new(
        task_id: &str,
        selectors: impl IntoIterator<Item = String>,
        context_files: &[String],
        updated_at: DateTime<Utc>,
    ) -> Self {
        Self {
            version: CONTEXT_CREATION_GRANT_VERSION,
            task_id: task_id.to_string(),
            selectors: selectors
                .into_iter()
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            context_files_sha256: context_files_sha256(context_files),
            generation: None,
            updated_at: Some(updated_at),
        }
    }

    /// Parse a history note; `None` for a note of another shape.
    // compat-until: 2027-01-06 (874f78eb1)
    pub fn from_note(note: &str) -> Option<Self> {
        serde_json::from_str(note).ok()
    }

    /// The history note recording this grant.
    pub fn to_note(&self) -> String {
        // A struct of strings and a number always serializes.
        serde_json::to_string(self).unwrap_or_default()
    }

    /// Stable identity of this exact record, for compare-and-set checks.
    pub fn identity(&self) -> String {
        // `updated_at` is a compatibility seal for older writers. Refreshing
        // that seal must not make an unchanged authorization look like a new
        // operator decision.
        let identity = (
            self.version,
            &self.task_id,
            &self.selectors,
            &self.context_files_sha256,
            &self.generation,
        );
        let encoded = serde_json::to_string(&identity).unwrap_or_default();
        crate::identity::sha256_hex(encoded.as_bytes())
    }
}

/// The creation authorization a task's history grants its current scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContextCreationState {
    /// No grant was ever recorded.
    Absent,
    /// The latest grant is well formed, belongs to this task, and is bound to
    /// the task's current `context_files` and envelope revision.
    Current(ContextCreationGrant),
    /// The latest grant cannot be trusted for the current scope: it is
    /// malformed, names another task, or the scope changed without it.
    Void,
}

impl ContextCreationState {
    /// Resolve the state from a task's history, oldest first.
    ///
    /// Reads [`TaskDecision::ContextCreationAuthorized`] first; only an entry
    /// with `decision == None` falls back to [`ContextCreationGrant::from_note`].
    /// An entry carrying a non-matching decision variant or malformed legacy
    /// note resolves to [`Self::Void`] rather than reviving an earlier grant.
    ///
    /// `sealed_at` is the envelope's carry-forward revision seal
    /// ([`crate::task::TaskEnvelopeV2::context_creation_sealed_at`]). When
    /// present, it must equal `updated_at` (and the grant itself must carry
    /// its recorded `updated_at`). When absent — legacy bundles written before
    /// the envelope seal existed — the grant's own `updated_at` must equal
    /// `updated_at`.
    pub fn resolve<'a, E: ContextCreationHistoryEvent + 'a>(
        task_id: &str,
        context_files: &[String],
        updated_at: DateTime<Utc>,
        sealed_at: Option<DateTime<Utc>>,
        events: impl DoubleEndedIterator<Item = &'a E>,
    ) -> Self {
        let mut events = events.rev();
        let Some(entry) =
            events.find(|item| item.event_name() == CONTEXT_CREATION_AUTHORIZED_EVENT)
        else {
            return Self::Absent;
        };
        let grant = match entry.event_decision() {
            Some(TaskDecision::ContextCreationAuthorized(grant)) => grant.clone(),
            Some(_) => return Self::Void,
            None => match entry.event_note().and_then(ContextCreationGrant::from_note) {
                Some(grant) => grant,
                None => return Self::Void,
            },
        };
        let scope = context_files.iter().collect::<BTreeSet<_>>();
        let canonical_order = grant.selectors.windows(2).all(|pair| pair[0] < pair[1]);
        let revision_sealed = match sealed_at {
            Some(sealed) => grant.updated_at.is_some() && sealed == updated_at,
            None => grant.updated_at == Some(updated_at),
        };
        if grant.version != CONTEXT_CREATION_GRANT_VERSION
            || grant.task_id != task_id
            || grant.context_files_sha256 != context_files_sha256(context_files)
            || !revision_sealed
            || grant.selectors.len() > MAX_CONTEXT_CREATION_SELECTORS
            || !canonical_order
            || !grant
                .selectors
                .iter()
                .all(|selector| scope.contains(selector))
        {
            return Self::Void;
        }
        Self::Current(grant)
    }

    /// The selectors currently authorized for creation.
    pub fn selectors(&self) -> &[String] {
        match self {
            Self::Current(grant) => &grant.selectors,
            Self::Absent | Self::Void => &[],
        }
    }

    /// Identity of the current grant record, `None` when none applies.
    pub fn identity(&self) -> Option<String> {
        match self {
            Self::Current(grant) => Some(grant.identity()),
            Self::Absent | Self::Void => None,
        }
    }

    /// The grant a write replacing the scope with `next_context_files` must
    /// record, or `None` when the current record already says it.
    ///
    /// Grants for selectors the write keeps are retained, `authorize` adds
    /// new ones, and every other grant is revoked. Once a task has any grant
    /// record, every scope write re-binds it to the new scope, so a void grant
    /// is replaced by an explicit revocation and cannot revive when a later
    /// write restores the scope it was bound to. Errors name a selector
    /// authorized outside the written scope or a grant over
    /// [`MAX_CONTEXT_CREATION_SELECTORS`].
    pub fn next_grant(
        &self,
        task_id: &str,
        next_context_files: &[String],
        authorize: &[String],
        updated_at: DateTime<Utc>,
    ) -> Result<Option<ContextCreationGrant>, TaskError> {
        let scope = next_context_files.iter().collect::<BTreeSet<_>>();
        if let Some(outside) = authorize.iter().find(|selector| !scope.contains(selector)) {
            return Err(TaskError::Invalid(format!(
                "creation authorization for `{outside}` must name a selector the write stores in context_files"
            )));
        }
        let granted = self
            .selectors()
            .iter()
            .filter(|selector| scope.contains(selector))
            .chain(authorize)
            .cloned()
            .collect::<BTreeSet<_>>();
        if granted.len() > MAX_CONTEXT_CREATION_SELECTORS {
            return Err(TaskError::Invalid(format!(
                "a task may hold at most {MAX_CONTEXT_CREATION_SELECTORS} selectors authorized for creation; this write would hold {}",
                granted.len()
            )));
        }
        if granted.is_empty() && matches!(self, Self::Absent) {
            return Ok(None);
        }
        let next = ContextCreationGrant::new(task_id, granted, next_context_files, updated_at);
        match self {
            Self::Current(current)
                if current.version == next.version
                    && current.task_id == next.task_id
                    && current.selectors == next.selectors
                    && current.context_files_sha256 == next.context_files_sha256 =>
            {
                Ok(None)
            }
            _ => Ok(Some(next)),
        }
    }
}

/// History record fields inspected by [`ContextCreationState::resolve`].
pub trait ContextCreationHistoryEvent {
    /// Event name (compared against [`CONTEXT_CREATION_AUTHORIZED_EVENT`]).
    fn event_name(&self) -> &str;

    /// Typed decision recorded on the event, when present.
    fn event_decision(&self) -> Option<&TaskDecision>;

    /// Legacy JSON note recorded on the event, consulted only when
    /// [`Self::event_decision`] is `None`.
    fn event_note(&self) -> Option<&str>;
}

impl ContextCreationHistoryEvent for TaskHistoryEntry {
    fn event_name(&self) -> &str {
        &self.event
    }

    fn event_decision(&self) -> Option<&TaskDecision> {
        self.decision.as_ref()
    }

    fn event_note(&self) -> Option<&str> {
        self.note.as_deref()
    }
}

impl ContextCreationHistoryEvent for TaskEventRowV2 {
    fn event_name(&self) -> &str {
        &self.event_type
    }

    fn event_decision(&self) -> Option<&TaskDecision> {
        self.decision.as_ref()
    }

    fn event_note(&self) -> Option<&str> {
        self.note.as_deref()
    }
}

/// Order-insensitive digest of a task's `context_files`.
pub fn context_files_sha256(context_files: &[String]) -> String {
    let set = context_files.iter().collect::<BTreeSet<_>>();
    let encoded = serde_json::to_string(&set).unwrap_or_default();
    crate::identity::sha256_hex(encoded.as_bytes())
}

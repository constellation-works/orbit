//! Task-level adapters over the existing authoritative predicates.

mod held_ready;
mod item;
mod merge_settlement;
mod parked_lock;
mod provider_limit_wait;
mod read;
mod stalled_review;
mod subject;

use chrono::{DateTime, Utc};
use orbit_common::governance::attention::filter::AttentionFilter;
use orbit_types::task::Task;
use orbit_types::tool::{AttentionDegraded, AttentionHost, AttentionItem, AttentionWorkspace};
use std::cell::OnceCell;
use std::collections::BTreeMap;

use crate::runtime::Run;

pub(super) use item::{
    attention_reason_full, attention_reason_parts, attention_task, finalize_attention_item,
    workspace_degraded,
};
pub(super) use read::{pending_commit_message, read_attention_sources};
pub(super) use subject::Subject;

/// Whether an attention source may call a forge or provider.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ProviderRead {
    /// Read the provider, using each source's own cache when it is fresh.
    Live,
    /// Read cached observations only. A miss records nothing and makes no call.
    CacheOnly,
}

/// Shared inputs for sources that inspect one workspace in an attention query.
pub(super) struct AttentionSourceContext<'a> {
    pub(super) runtime: &'a Run,
    pub(super) workspace: &'a AttentionWorkspace,
    pub(super) host: &'a AttentionHost,
    pub(super) filter: &'a AttentionFilter,
    pub(super) now: DateTime<Utc>,
}

#[derive(Clone, Default)]
pub(super) struct AttentionCandidates {
    pub items: Vec<AttentionItem>,
    pub degraded: Vec<AttentionDegraded>,
    pub timings: BTreeMap<String, u128>,
}

/// The one open-task metadata listing shared by every attention source in
/// a single `attention_query` for one workspace. Loaded lazily on first
/// use, so a query that selects no task-backed source pays no listing, and
/// every later source reuses the first source's result (or its error,
/// rendered by each source in its own degraded shape).
#[derive(Default)]
pub(super) struct SharedOpenTasks {
    cell: OnceCell<Result<Vec<Task>, String>>,
}

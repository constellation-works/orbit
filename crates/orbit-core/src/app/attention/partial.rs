//! What one workspace read has returned so far, held where the caller can
//! still take it when the read runs out of time.

use orbit_common::governance::attention::filter::AttentionFilter;
use orbit_types::tool::{AttentionKind, AttentionWorkspace};
use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::source::{AttentionCandidates, workspace_degraded};

/// The sources that have answered, and everything they returned.
#[derive(Clone, Default)]
pub(super) struct Answered {
    pub(super) kinds: BTreeSet<AttentionKind>,
    pub(super) candidates: AttentionCandidates,
}

impl Answered {
    /// The candidates of a read past its deadline: what the finished sources
    /// returned, and a `source_timeout` for each selected kind that got no
    /// answer, so none of them looks empty and complete.
    pub(super) fn timed_out(
        self,
        workspace: &AttentionWorkspace,
        filter: &AttentionFilter,
        reads_runtime: bool,
        message: &str,
    ) -> AttentionCandidates {
        let Self {
            kinds,
            mut candidates,
        } = self;
        candidates.degraded.extend(
            filter
                .kinds
                .iter()
                .filter(|kind| !kinds.contains(kind))
                // Withheld host health is reported once for the whole read.
                .filter(|kind| reads_runtime || **kind != AttentionKind::HostUnhealthy)
                .map(|kind| {
                    workspace_degraded(workspace, kind.as_str(), "source_timeout", message)
                }),
        );
        candidates
    }
}

/// Shared between one workspace's worker, which publishes after each source,
/// and the read that stops waiting for it at the deadline.
#[derive(Default)]
pub(super) struct ReadProgress(Mutex<Answered>);

impl ReadProgress {
    /// Record that the sources of `kinds` have answered. `candidates` is the
    /// worker's whole accumulation, which only ever grows.
    pub(super) fn publish(
        &self,
        candidates: &AttentionCandidates,
        kinds: impl IntoIterator<Item = AttentionKind>,
    ) {
        let mut answered = self.lock();
        answered.kinds.extend(kinds);
        answered.candidates = candidates.clone();
    }

    /// What has been published.
    pub(super) fn answered(&self) -> Answered {
        self.lock().clone()
    }

    fn lock(&self) -> MutexGuard<'_, Answered> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

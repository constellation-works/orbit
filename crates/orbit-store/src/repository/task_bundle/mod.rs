//! Task bundle storage, row construction, and selection over the generated index.
//! The `acceptance` module owns acceptance-criteria rendering and parsing.
//! The `artifact_paths` module owns artifact path normalization and safe resolution.
//! The `sequencing` module owns monotonic event and comment sequence calculations.
//! The `envelope_cache` module owns freshness-stamped reuse of parsed envelopes.
//! The `repair_gate` module bounds repeated automatic index rebuilds that keep failing over
//! unchanged bundles.

mod acceptance;
mod artifact_paths;
mod creation_grant;
pub(crate) mod envelope_cache;
mod event;
mod index;
#[cfg(feature = "test-support")]
pub(crate) mod lock_timeout_hook;
mod materialize;
mod parallel;
mod repair_gate;
mod sequencing;
mod store;

pub(crate) use acceptance::{parse_acceptance, render_acceptance};
pub(crate) use artifact_paths::{normalize_v2_artifact_path, resolve_v2_artifact_file_path};
pub(crate) use creation_grant::{creation_state, make_creation_grant};
pub(crate) use envelope_cache::{EnvelopeCache, persisted_file_stamp};
pub(crate) use event::{
    StatusWrite, event_row, guard_reopened, history_entry_row, pending_done_resolves,
    tags_changed_event,
};
pub(crate) use index::{IndexScope, IndexUsable, TaskIndexSelector};
pub(crate) use materialize::{
    task_and_events_from_bundle, task_comment_from_row, task_from_bundle, task_history_from_events,
};
pub(crate) use parallel::parallel_chunks;
#[cfg(any(test, doc))]
pub(crate) use repair_gate::RepairGate;
pub(crate) use sequencing::{next_event_id, next_sequence};
pub(crate) use store::{
    BundleWriteHold, COMMIT_LEASE_DIR, TaskBundleStoreV2, TaskBundleV2, TaskDocumentV2,
    commit_lease_path,
};
#[cfg(any(test, feature = "test-support"))]
pub(crate) use store::{CANONICAL_BUNDLE_READS, LIGHTWEIGHT_BUNDLE_READS, LISTING_BUNDLE_READS};

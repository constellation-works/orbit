//! CI evidence snapshot wire contracts, including [`CiEvidenceSnapshot`],
//! [`CiFailureRow`], retryable error entries
//! (`retryable_errors[]` / deferred `reasons[]`) and the job- and step-bound
//! `diagnostic_unit` carried on current failure rows, and the one rule that
//! classifies a cancelled job or run as inconclusive evidence
//! ([`is_inconclusive_cancellation`]), shared by collection and filing.
//!
//! Collection (`collect_ci_evidence`) writes these entries and the CI-failure
//! sweep's filing step reads them back. Enums serialize to their wire literals:
//! most are snake_case (`repo_view`), and `CiErrorOperation::TaskAdd` is the
//! dotted `orbit.task.add`. Unknown enum literals are kept verbatim through
//! each enum's `Other` variant. This guarantee applies to those strings; filing
//! normalizes the surrounding row before it writes deferred reasons.
//! `gap` is additive and omitted when absent. Key order is part of the persisted
//! bytes and differs by writer, so keep each form as listed:
//!
//! - Typed serializer ([`CiRetryableError::to_json`]): `stage`, `operation`,
//!   `run_id`, `job_id`, `retryable`, `message`, `gap`. `run_id` and `job_id`
//!   are written when `with_run_id` or `with_job_id` set them (`null` for a
//!   `None`) and omitted otherwise, as a bare `new(..).to_json()` in
//!   `escalation.rs` omits them.
//! - Filed `reasons[]`: every reason goes through the typed serializer, so it
//!   takes that order even when the collector wrote another. The filer's
//!   `normalize_retryable_error` (`sweep_filing/ci_failure/evidence.rs`)
//!   rebuilds each snapshot entry first, with both `run_id` and `job_id`
//!   present (`null` when missing or null). In particular, a collected
//!   run-level row omits `job_id`, while its filed reason writes `job_id: null`.
//! - Collected run-level rows (`collect.rs`, `refs.rs`, and `investigate.rs`
//!   outside its per-job loop): `stage`, `operation`, `run_id`, `retryable`,
//!   `message`, then `gap` when set. `run_id` is always present, `null` when
//!   the failure had none. There is no `job_id` key.
//! - Collected job rows (the per-job loop in `investigate.rs`): `stage`,
//!   `operation`, `run_id`, `retryable`, `message`, then `job_id` appended
//!   last, after `message`. `job_id` is always present, copied from the failed
//!   job (`null` when it has none). The append keeps insertion order because
//!   the workspace enables `serde_json`'s `preserve_order` feature.
//! - Bound diagnostic units ([`BoundCiDiagnosticUnit::to_json`]):
//!   - `runner_command`: `kind`, `complete`, `text`, `returned_bytes` (when
//!     present), `step_attribution` (when present), `job_id`, `step`.
//!   - `runner_failure_regions`: `kind`, `complete`, `command_complete`,
//!     `selection_complete`, `text`, `returned_bytes`, `command_bytes`,
//!     `retained_source_bytes`, `omitted_bytes`,
//!     `assertion_payload_omitted_bytes`, `failure_anchor_count`,
//!     `byte_ranges` (when present), `step_attribution` (when present),
//!     `job_id`, `step`.

#[macro_use]
mod literal_enum;
mod cancellation;
mod dependency;
mod diagnostic_unit;
mod retryable;
mod row;
mod snapshot;

pub use cancellation::*;
pub use dependency::*;
pub use diagnostic_unit::*;
pub use retryable::*;
pub use row::*;
pub use snapshot::*;

/// Byte cap on a complete bound `runner_command` diagnostic unit.
pub const MAX_BOUND_RUNNER_COMMAND_BYTES: usize = 262_144;

/// Byte cap on a bound `runner_failure_regions` selection.
pub const MAX_BOUND_FAILURE_REGIONS_BYTES: usize = 65_536;

/// Where collection records a job's concurrency-cancellation annotation.
pub const CONCURRENCY_CANCELLATION_FIELD: &str = "concurrency_cancellation";

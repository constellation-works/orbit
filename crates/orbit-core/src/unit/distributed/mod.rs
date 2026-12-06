//! Owner-side read-only surface of the distributed drain: the admission
//! preflight probe ([design §4.1]) and receipt reconciliation ([spec]).
//!
//! # Authority
//!
//! SSH login establishes owner access [ORB-12564]. There is no destination
//! callers file, forced-command acceptance, key-bound proof, or replacement
//! identity registry. What still decides a call here is the capability the
//! destination serves this caller — `agent` or `operator` — plus the trusted
//! runtime facts this module reads. The capability is resolved by the tool
//! chokepoint and nowhere else: both read-only tools carry a governed row
//! whose allowed set is `agent` or `operator`, so a caller the chokepoint
//! cannot identify is refused before any function here runs, and a CLI caller
//! — whose authority lives in the process envelope rather than in the session
//! `orbit tool run` builds — is admitted on the same terms as an MCP one
//! [ORB-12582]. A machine label forwarded by an SSH proxy or the federated mux
//! is attribution: it names a receipt namespace and appears in diagnostics,
//! and it never adds a capability the caller did not already hold.
//!
//! # The mutating half
//!
//! Nothing in the read-only surface creates an admission receipt, a claim, a
//! reservation, or a task transition, and nothing here grants execution
//! authority. The mutating entry points a follower's drain needs — pull, run
//! binding and settlement — live in `serve` [ORB-13625]. They still name
//! [`ensure_distributed_mutation_available`], so turning the whole feature off
//! again is one source change. Completion approval, revocation and recovery
//! are not among them: those stay owner-operator actions on the dashboard.
//!
//! # The retained entry points
//!
//! This module also owns [`drain_entry_admission`] [ORB-12500]:
//! the one decision an explicit ship, an explicit owner drain and a replay all
//! take before they dispatch anything. It is here rather than beside any one
//! of them because its whole purpose is that none of them keeps a private idea
//! of what the host is already doing.
//!
//! [design §4.1]: ../../../../../docs/design/distributed-drain/2_design.md
//! [spec]: ../../../../../docs/design/distributed-drain/specs/task-pull.md

#[cfg(feature = "test-support")]
pub(crate) mod admission_checkpoint;
mod admission_port;
mod auth_failures;
mod auth_recovery;

mod auto_task_port;
mod claimed_review;
mod contract;
mod entry;
mod experiment_port;
mod final_recovery;
mod follower;
mod host_provider_hold;
mod job_port;
mod leaf_hydration;
mod leaf_settlements;
mod owner_repair;
mod plugin_context_port;
mod probe;

mod provider_observation;
mod pull_waiting;
mod review_port;
mod serve;
mod settlement;
mod task_port;
mod work_fit;

pub(crate) use admission_port::DistributedAdmissionPort;
pub(crate) use auth_failures::{pilot_run_crew_from_draws, provider_auth_failures};
pub(crate) use auth_recovery::{active_pull_auth_exclusions, recover_pull_auth_exclusions};
pub(crate) use auto_task_port::DistributedAutoTaskPort;
pub(crate) use claimed_review::claimed_review_carry;
#[cfg_attr(
    not(feature = "test-support"),
    allow(unused_imports, reason = "exposed to test-support callers")
)]
pub use contract::OWNER_COMPLETION_POLICY;
pub use contract::{
    DeclaredCallerContract, ensure_distributed_mutation_available, owner_binary_version,
};
pub(crate) use contract::{
    claimed_review_refusal, local_review_before_pr, owner_completion_authority,
    owner_protocol_error, probe_pull_contract,
};
#[cfg_attr(
    not(feature = "test-support"),
    allow(unused_imports, reason = "exposed to test-support callers")
)]
pub use entry::{DrainEntryAdmission, DrainEntryRefusal};
pub use entry::{RESOURCE_THROTTLED, admission_resource_throttle, drain_entry_admission};
pub(crate) use experiment_port::DistributedExperimentPort;
pub use follower::{
    PULL_START_CONFLICT_ARG_IDS, PULL_START_HOST_REQUIRES_ARG_ID, PullStartOptionsSupplied,
    WorkspacePullRequest, pull_gate_drift, pull_start_review_refusal, submit_workspace_pull_run,
};
pub(crate) use follower::{
    PullPassRecord, pull_drain_checkout_refusal, record_pull_pass, resolve_pull_destination,
    take_pull_single_pass,
};
pub(crate) use job_port::JobPort;
#[cfg_attr(
    not(feature = "test-support"),
    allow(unused_imports, reason = "exposed to test-support callers")
)]
pub use leaf_hydration::{
    DEFAULT_LEAF_HYDRATION_LIMIT, LeafHydrationRow, MAX_LEAF_HYDRATION_LIMIT,
};
pub use leaf_hydration::{
    FollowerRunObserver, LeafHydrationOutcome, LeafHydrationReport, LeafHydrationRequest,
    hydrate_leaf_run_evidence,
};
pub(crate) use leaf_settlements::{LateClaimAttribution, scorecard_claims};
#[cfg_attr(
    not(feature = "test-support"),
    allow(unused_imports, reason = "exposed to test-support callers")
)]
pub use leaf_settlements::{LeafRunEvidenceView, SettlementAccounting, SettlementOutcome};
pub use leaf_settlements::{LeafSettlement, leaf_settlements};
pub(crate) use owner_repair::{OwnerRepairDrain, owner_repair_fallback};
pub(crate) use plugin_context_port::DistributedPluginContextPort;
pub(crate) use probe::lookup_admission_receipt;
#[cfg_attr(
    not(feature = "test-support"),
    allow(unused_imports, reason = "exposed to test-support callers")
)]
pub use probe::{
    AdmissionReceiptLookup, AdmissionReceiptLookupOutcome, DrainProbeReport, DrainProbeSession,
};
pub use probe::{drain_probe, inspect_admission_receipt_storage, inspect_distributed_claims};
pub(crate) use pull_waiting::OwnerAnswer;
pub(crate) use review_port::ReviewPort;
#[cfg_attr(
    not(feature = "test-support"),
    allow(unused_imports, reason = "exposed to test-support callers")
)]
pub use serve::{LateEffortReportResult, TaskPullResponse, serve_claim_effort};
pub(crate) use serve::{
    admission_boundary, admitted_claim_receipt, observe_accepted_claim_handoff,
    observe_landing_handoff, serve_claim_effort_with_crew,
};
pub use serve::{
    compact_admission_receipts, serve_claim_bind, serve_claim_settle, serve_task_pull,
};
pub(crate) use settlement::{
    OWNER_BUSY_EPISODE_LIMIT, claim_failure_excludes_crew, claim_failure_suppresses_host,
    crew_window_from, is_delivery_refusal_code, is_owner_refusal, is_owner_transport_failure,
    owner_refusal_code, pull_drain_admissions, settlement_refusal_backoff,
};
#[cfg_attr(
    not(feature = "test-support"),
    allow(unused_imports, reason = "exposed to test-support callers")
)]
pub use settlement::{
    OwnerBusyBackoff, PullLeafClaim, pull_drain_crew_window, pull_drain_refused_settlements,
    pull_leaf_claim,
};
pub use settlement::{
    PendingPullSettlements, PullCrewWindow, RefusedPullSettlement, pull_drain_claimed_leaves,
};
pub(crate) use task_port::TaskPort;
pub(crate) use work_fit::{
    PullWorkFit, prepare_pull_capacity, pull_work_fit, reconcile_pull_capacity,
    release_pull_capacity,
};

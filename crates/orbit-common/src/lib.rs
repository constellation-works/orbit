//! Shared mechanism crate for the Orbit workspace.
//!
//! Domain contracts live in `orbit-types`. This crate owns `OrbitError` and
//! responsibility-based helpers: governance, filesystem, process, storage,
//! protocol, observability, security, and text.

#![deny(clippy::print_stderr, clippy::print_stdout)]
#![cfg_attr(test, allow(clippy::expect_used, clippy::unwrap_used))]
#![cfg_attr(
    not(any(test, feature = "test-support")),
    deny(clippy::disallowed_methods)
)]

pub mod env;
pub mod env_vars;
mod error;
pub mod fs;
pub mod governance;
pub mod migration;
pub mod model;
pub mod model_defaults;
pub mod observability;
pub mod process;
pub mod protocol;
pub mod security;
pub mod storage;
pub mod test_env;
pub mod text;

#[cfg(test)]
isolate_test_process!();

pub mod test_fixtures;
pub mod test_process;

pub use env::Env;
pub use error::{
    ArtifactOrigin, ArtifactOriginMode, ArtifactPayloadFault, BoundWorkspace, BoundWorkspaceRemedy,
    CandidateAbsorbed, ClaimRefusalKind, ConflictedFile, DecisionRefusalCode,
    DependencyNotDelivered, ForceOverridableKind, ForceOverridableRefusal, ForgePushHoldFailure,
    GithubCoreQuotaHold, HostRegistryCode, JSON_RPC_INVALID_PARAMS_CODE,
    JSON_RPC_INVALID_REQUEST_CODE, JSON_RPC_METHOD_NOT_FOUND_CODE, LOCK_BUSY_ERROR_CODE,
    McpErrorSurface, NotFoundKind, NoticeRefusalCode, OUTCOME_UNKNOWN_ERROR_CODE, OrbitError,
    PreAdmissionSetupFailure, PrivateVcsFailure, PrivateVcsFailureClass, ProviderReadThrottle,
    REQUEUE_REASON_REQUIRED_MESSAGE, RecoverableVcsConflict, RemoteToolCode,
    ResidentCheckpointRefused, RunBindingRefusalCode, SourceRepairAuthorityRefusal,
    SourceRepairReaderText, SourceRepairRunStateRefusal, SqliteContention, StorageLayer,
    TaskPilotRefusalCode, UnknownWorkspaceSelector, UpgradeAdmissionRefusal,
    UpgradeAdmissionRefusalKind, WorkflowEvidenceUnavailable, WorkspaceClaimHeld,
    is_lock_busy_message, is_usable_reset, json_rpc_peer_request_response, not_found_guidance,
    source_repair_reader_text,
};
pub use model::pricing::derive_cost_usd;
pub use tracing;

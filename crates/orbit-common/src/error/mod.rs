//! Workspace surface error type (`OrbitError`), structured refusal payloads, and error
//! classification helpers, including the lock-timeout evidence and read-only/access I/O
//! classifiers that `fs` re-exports; imports `governance` and `orbit-types`.

mod classification;
mod conversions;
#[path = "kind/mod.rs"]
mod kinds;
mod orbit_error;
mod reader;

pub use classification::{
    JSON_RPC_INVALID_PARAMS_CODE, JSON_RPC_INVALID_REQUEST_CODE, JSON_RPC_METHOD_NOT_FOUND_CODE,
    LOCK_BUSY_ERROR_CODE, OUTCOME_UNKNOWN_ERROR_CODE, is_lock_busy_message,
    json_rpc_peer_request_response,
};
pub use kinds::{
    ArtifactOrigin, ArtifactOriginMode, ArtifactPayloadFault, BoundWorkspace, BoundWorkspaceRemedy,
    CandidateAbsorbed, ClaimRefusalKind, ConflictedFile, DecisionRefusalCode,
    DependencyNotDelivered, ForceOverridableKind, ForceOverridableRefusal, ForgePushHoldFailure,
    FrictionNotLocal, GithubCoreQuotaHold, HostRegistryCode, NotFoundKind, NoticeRefusalCode,
    PreAdmissionSetupFailure, PrivateVcsFailure, PrivateVcsFailureClass, ProviderReadThrottle,
    RecoverableVcsConflict, RemoteToolCode, ResidentCheckpointRefused, RunBindingRefusalCode,
    SourceRepairAuthorityRefusal, SourceRepairRunStateRefusal, SqliteContention, StorageLayer,
    TaskPilotRefusalCode, UnknownWorkspaceSelector, UpgradeAdmissionRefusal,
    UpgradeAdmissionRefusalKind, WorkflowEvidenceUnavailable, WorkspaceClaimHeld, is_usable_reset,
};
pub use kinds::{FileLockHolderInfo, FileLockTimeout, is_readonly_or_access_error};
pub(crate) use kinds::{describe_shared_holders, write_access_error_message};
pub use orbit_error::guidance as not_found_guidance;
pub use orbit_error::{McpErrorSurface, OrbitError, REQUEUE_REASON_REQUIRED_MESSAGE};
pub use reader::{SourceRepairReaderText, source_repair_reader_text};

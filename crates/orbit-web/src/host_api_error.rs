//! Shared host and forward error codes for dashboard HTTP handlers and tunnels.

use axum::http::StatusCode;
use orbit_common::{HostRegistryCode, OrbitError, RemoteToolCode, StorageLayer};
use serde::Serialize;

/// The error code of every host and forward failure the dashboard reports,
/// in the CLI's vocabulary, so `/api/hosts/*`, `/api/forward/*` and workspace
/// registration answer `orbit host --json`'s typed refusals verbatim. The
/// wire spelling and HTTP status are decided here once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum HostApiErrorCode {
    /// A refusal of the operator host registry.
    Registry(HostRegistryCode),
    HostConfiguration,
    InvalidInput,
    ForwardSocketUnavailable,
    UnreachableDestination,
    AmbiguousDestination,
    OutcomeUnknown,
    ProcessTimeout,
    ExecutionFailed,
    WorkspaceError,
    IoError,
    InternalError,
    CapabilityDenied,
    NotFound,
    /// A code a remote answered with that this dashboard does not decide on,
    /// kept as received.
    Remote(String),
}

impl HostApiErrorCode {
    /// Every registry code, so a received spelling parses to its variant.
    const REGISTRY: [HostRegistryCode; 12] = [
        HostRegistryCode::HostFileConflict,
        HostRegistryCode::HostExists,
        HostRegistryCode::HostNameConflict,
        HostRegistryCode::TaskPrefixConflict,
        HostRegistryCode::HostIsLocal,
        HostRegistryCode::HostTooOld,
        HostRegistryCode::HostIdentityMismatch,
        HostRegistryCode::UnknownHost,
        HostRegistryCode::HostInUse,
        HostRegistryCode::UnknownTaskPrefix,
        HostRegistryCode::TaskPrefixRemote,
        HostRegistryCode::OwnerUnreachable,
    ];

    /// The code for every error a host operation returns.
    pub(crate) fn from_orbit_error(error: &OrbitError) -> Self {
        match error {
            OrbitError::HostRegistry { code, .. } => Self::Registry(*code),
            OrbitError::HostConfiguration { .. } => Self::HostConfiguration,
            OrbitError::InvalidInput(_)
            | OrbitError::InvalidInputDiagnostic { .. }
            | OrbitError::UnknownWorkspaceSelector(_)
            | OrbitError::ClaimRefused { .. } => Self::InvalidInput,
            OrbitError::UnreachableDestination(_) => Self::UnreachableDestination,
            OrbitError::AmbiguousDestination(_) => Self::AmbiguousDestination,
            OrbitError::OutcomeUnknown { .. } => Self::OutcomeUnknown,
            OrbitError::RemoteTool { code, .. } => Self::from_remote(code),
            OrbitError::ProcessTimeout { .. } => Self::ProcessTimeout,
            OrbitError::Execution(_)
            | OrbitError::PrivateVcs(_)
            | OrbitError::ForgeUnavailable(_)
            | OrbitError::WorkflowEvidenceUnavailable(_)
            | OrbitError::ExecutionTimeout { .. } => Self::ExecutionFailed,
            OrbitError::WorkspaceError(_) => Self::WorkspaceError,
            OrbitError::Io(_)
            | OrbitError::StorageAccessDenied {
                layer: StorageLayer::Io,
                ..
            }
            | OrbitError::StorageLockBusy {
                layer: StorageLayer::Io,
                ..
            } => Self::IoError,
            _ => Self::InternalError,
        }
    }

    /// Parse a remote's code once: a spelling this dashboard decides on
    /// becomes its variant, any other stays [`Self::Remote`].
    fn from_remote(code: &RemoteToolCode) -> Self {
        match code {
            RemoteToolCode::InvalidInput => Self::InvalidInput,
            RemoteToolCode::HostConfiguration => Self::HostConfiguration,
            RemoteToolCode::NotFound => Self::NotFound,
            RemoteToolCode::CapabilityDenied => Self::CapabilityDenied,
            other => Self::from_wire(other.as_str()),
        }
    }

    fn from_wire(code: &str) -> Self {
        if let Some(registry) = Self::REGISTRY
            .into_iter()
            .find(|known| known.as_str() == code)
        {
            return Self::Registry(registry);
        }
        match code {
            "forward_socket_unavailable" => Self::ForwardSocketUnavailable,
            "unreachable_destination" => Self::UnreachableDestination,
            "ambiguous_destination" => Self::AmbiguousDestination,
            "outcome_unknown" => Self::OutcomeUnknown,
            "process_timeout" => Self::ProcessTimeout,
            "execution_failed" => Self::ExecutionFailed,
            "workspace_error" => Self::WorkspaceError,
            "io_error" => Self::IoError,
            "internal_error" => Self::InternalError,
            other => Self::Remote(other.to_string()),
        }
    }

    /// The snake_case wire spelling.
    pub(crate) fn as_str(&self) -> &str {
        match self {
            Self::Registry(code) => code.as_str(),
            Self::HostConfiguration => "host_configuration",
            Self::InvalidInput => "invalid_input",
            Self::ForwardSocketUnavailable => "forward_socket_unavailable",
            Self::UnreachableDestination => "unreachable_destination",
            Self::AmbiguousDestination => "ambiguous_destination",
            Self::OutcomeUnknown => "outcome_unknown",
            Self::ProcessTimeout => "process_timeout",
            Self::ExecutionFailed => "execution_failed",
            Self::WorkspaceError => "workspace_error",
            Self::IoError => "io_error",
            Self::InternalError => "internal_error",
            Self::CapabilityDenied => "capability_denied",
            Self::NotFound => "not_found",
            Self::Remote(code) => code.as_str(),
        }
    }

    /// The HTTP status this code answers with.
    pub(crate) fn http_status(&self) -> StatusCode {
        match self {
            Self::Registry(code) => match code {
                HostRegistryCode::UnknownHost => StatusCode::NOT_FOUND,
                HostRegistryCode::HostExists
                | HostRegistryCode::HostNameConflict
                | HostRegistryCode::TaskPrefixConflict
                | HostRegistryCode::HostIsLocal
                | HostRegistryCode::HostInUse
                | HostRegistryCode::HostFileConflict
                | HostRegistryCode::HostIdentityMismatch
                | HostRegistryCode::HostTooOld => StatusCode::CONFLICT,
                HostRegistryCode::UnknownTaskPrefix
                | HostRegistryCode::TaskPrefixRemote
                | HostRegistryCode::OwnerUnreachable => StatusCode::INTERNAL_SERVER_ERROR,
            },
            Self::InvalidInput => StatusCode::BAD_REQUEST,
            Self::ForwardSocketUnavailable => StatusCode::FORBIDDEN,
            Self::AmbiguousDestination => StatusCode::CONFLICT,
            Self::UnreachableDestination | Self::OutcomeUnknown | Self::ProcessTimeout => {
                StatusCode::BAD_GATEWAY
            }
            Self::HostConfiguration
            | Self::ExecutionFailed
            | Self::WorkspaceError
            | Self::IoError
            | Self::InternalError
            | Self::CapabilityDenied
            | Self::NotFound
            | Self::Remote(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl Serialize for HostApiErrorCode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

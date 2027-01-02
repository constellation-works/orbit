use serde::{Deserialize, Serialize};

/// Why the owner refused a distributed-execution claim or handoff mutation, or
/// a write that a live claim forbids.
///
/// Every kind is reported as the invalid-input refusal it has always been;
/// the kind lets callers decide how to answer it without reading its text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaimRefusalKind {
    /// The claim acted under is not the owner's current claim, or no longer
    /// is in the phase the action was prepared against.
    StaleClaim,
    /// No claim or accepted handoff with this id is current on the owner.
    NotCurrent,
    /// The candidate offered does not match the one the handoff recorded.
    HandoffCandidateMismatch,
    /// The handoff identity does not match the accepted record.
    HandoffIdentityMismatch,
    /// The repository's validation requirements changed since the handoff.
    ValidationRequirementsChanged,
    /// The landing authority recorded at approval was revoked.
    LandingAuthorityRevoked,
    /// The handoff has already landed.
    HandoffAlreadyLanded,
    /// A merge intent was recorded externally and has not been reconciled.
    UnresolvedMergeIntent,
    /// A merge-intent replay needs reconciliation before it can proceed.
    MergeIntentReplayUnreconciled,
    /// The write would start work on files another live claim holds.
    FootprintOverlap,
    /// A protecting execution claim refuses an unscoped write to its task.
    ActiveClaim,
}

impl ClaimRefusalKind {
    /// The refusal text the store has always reported for this kind.
    pub fn message(self) -> &'static str {
        match self {
            Self::StaleClaim => "stale_claim",
            Self::NotCurrent => "claim or handoff is not current on this owner",
            Self::HandoffCandidateMismatch => "handoff candidate mismatch",
            Self::HandoffIdentityMismatch => "handoff identity mismatch",
            Self::ValidationRequirementsChanged => "validation requirements changed",
            Self::LandingAuthorityRevoked => "landing authority revoked",
            Self::HandoffAlreadyLanded => "handoff has already landed",
            Self::UnresolvedMergeIntent => "unresolved external merge intent",
            Self::MergeIntentReplayUnreconciled => "merge intent replay requires reconciliation",
            Self::FootprintOverlap => "task footprint overlaps an execution claim",
            Self::ActiveClaim => "active execution claim requires a claim-scoped mutation",
        }
    }
}

/// Which guard refused a write that `--force` (the dashboard's Force)
/// overrides. Callers branch on this kind, never on message text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ForceOverridableKind {
    /// A non-terminal local run still owns the task.
    RunStillOwnsTask,
    /// Delete was asked for a task outside `proposed` or `rejected`.
    DeleteOutsideProposedOrRejected,
}

impl ForceOverridableKind {
    /// The stable token every surface reports for this guard.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RunStillOwnsTask => "run_still_owns_task",
            Self::DeleteOutsideProposedOrRejected => "delete_outside_proposed_or_rejected",
        }
    }
}

impl std::fmt::Display for ForceOverridableKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Evidence behind [`crate::OrbitError::ForceOverridable`]: the guard that
/// refused, its human message, and the facts a caller needs to name the
/// guard without parsing the message. Boxed so the rare refusal does not
/// widen every `Result<_, OrbitError>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ForceOverridableRefusal {
    /// The guard that refused.
    pub kind: ForceOverridableKind,
    /// The refusal text, without the `invalid input: ` prefix.
    pub message: String,
    /// The owning run, for [`ForceOverridableKind::RunStillOwnsTask`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// The owning run's state, for [`ForceOverridableKind::RunStillOwnsTask`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_state: Option<String>,
    /// The task's status, for [`ForceOverridableKind::DeleteOutsideProposedOrRejected`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_status: Option<String>,
}

/// Stable refusal codes of the operator host registry (`orbit host`, the
/// host file and its consumers). The serialized name is the code callers
/// match on, so each variant is protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HostRegistryCode {
    /// The retired legacy destinations file exists.
    HostFileConflict,
    /// The probed `machine_id` is already registered.
    HostExists,
    /// A host name is already used by an entry or the local host.
    HostNameConflict,
    /// A task prefix is already used by an entry or the local host.
    TaskPrefixConflict,
    /// The request names, or the probe answered as, the local host.
    HostIsLocal,
    /// The remote predates host identity in its discovery envelope.
    HostTooOld,
    /// A live probe answered with a different identity than the entry.
    HostIdentityMismatch,
    /// No host matches the given name or machine id.
    UnknownHost,
    /// A local replica checkout or running pull drain depends on the host.
    HostInUse,
    /// A task id's prefix is neither this host's nor a registered host's
    /// [ORB-14449].
    UnknownTaskPrefix,
    /// A server that does not relay was asked, by id only, for a task whose
    /// prefix names a registered remote host.
    TaskPrefixRemote,
    /// The host a task id's prefix names did not answer before the call was
    /// delivered.
    OwnerUnreachable,
}

impl HostRegistryCode {
    /// Parse a stable host registry wire token.
    pub fn from_wire(code: &str) -> Option<Self> {
        match code {
            "host_file_conflict" => Some(Self::HostFileConflict),
            "host_exists" => Some(Self::HostExists),
            "host_name_conflict" => Some(Self::HostNameConflict),
            "task_prefix_conflict" => Some(Self::TaskPrefixConflict),
            "host_is_local" => Some(Self::HostIsLocal),
            "host_too_old" => Some(Self::HostTooOld),
            "host_identity_mismatch" => Some(Self::HostIdentityMismatch),
            "unknown_host" => Some(Self::UnknownHost),
            "host_in_use" => Some(Self::HostInUse),
            "unknown_task_prefix" => Some(Self::UnknownTaskPrefix),
            "task_prefix_remote" => Some(Self::TaskPrefixRemote),
            "owner_unreachable" => Some(Self::OwnerUnreachable),
            _ => None,
        }
    }

    /// Return the stable wire token that CLI and remote clients branch on.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HostFileConflict => "host_file_conflict",
            Self::HostExists => "host_exists",
            Self::HostNameConflict => "host_name_conflict",
            Self::TaskPrefixConflict => "task_prefix_conflict",
            Self::HostIsLocal => "host_is_local",
            Self::HostTooOld => "host_too_old",
            Self::HostIdentityMismatch => "host_identity_mismatch",
            Self::UnknownHost => "unknown_host",
            Self::HostInUse => "host_in_use",
            Self::UnknownTaskPrefix => "unknown_task_prefix",
            Self::TaskPrefixRemote => "task_prefix_remote",
            Self::OwnerUnreachable => "owner_unreachable",
        }
    }
}

impl std::fmt::Display for HostRegistryCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The stable machine code of an [`OrbitError::RemoteTool`]: what a remote
/// owner, plugin backend or broker answered with.
///
/// Named variants are exactly the codes Orbit decides on; any other code is
/// kept verbatim in [`Self::Other`]. Parse a received code once with
/// [`From`], which never yields `Other` for a named spelling, then match the
/// variant. It serializes, displays and debug-prints as the received string,
/// so every wire spelling round-trips byte-for-byte.
///
/// [`OrbitError::RemoteTool`]: crate::OrbitError::RemoteTool
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum RemoteToolCode {
    /// The call lost only to a lock-wait deadline; it can succeed unchanged
    /// later.
    LockBusy,
    /// The requested record does not exist on the remote.
    NotFound,
    /// The remote's protocol contract differs from this build's.
    ProtocolSkew,
    /// The call could not reach the plugin broker.
    PluginBrokerUnavailable,
    /// The remote rejected the request's input; nothing was decided.
    InvalidInput,
    /// The remote host's own configuration is invalid; the request was not judged.
    HostConfiguration,
    /// The remote's catalog role refused the call, before any capability
    /// grant was consulted.
    CapabilityRefused,
    /// The caller's capability grant does not cover the call.
    CapabilityDenied,
    /// The remote's policy refused the call.
    PolicyDenied,
    /// Any other code, exactly as received.
    Other(String),
}

impl RemoteToolCode {
    const NAMED: [Self; 9] = [
        Self::LockBusy,
        Self::NotFound,
        Self::ProtocolSkew,
        Self::PluginBrokerUnavailable,
        Self::InvalidInput,
        Self::HostConfiguration,
        Self::CapabilityRefused,
        Self::CapabilityDenied,
        Self::PolicyDenied,
    ];

    /// The wire spelling of this code.
    pub const fn as_str(&self) -> &str {
        match self {
            Self::LockBusy => "lock_busy",
            Self::NotFound => "not_found",
            Self::ProtocolSkew => "protocol_skew",
            Self::PluginBrokerUnavailable => "plugin_broker_unavailable",
            Self::InvalidInput => "invalid_input",
            Self::HostConfiguration => "host_configuration",
            Self::CapabilityRefused => "capability_refused",
            Self::CapabilityDenied => "capability_denied",
            Self::PolicyDenied => "policy_denied",
            Self::Other(code) => code.as_str(),
        }
    }
}

impl From<String> for RemoteToolCode {
    fn from(code: String) -> Self {
        Self::NAMED
            .into_iter()
            .find(|named| named.as_str() == code)
            .unwrap_or(Self::Other(code))
    }
}

impl From<&str> for RemoteToolCode {
    fn from(code: &str) -> Self {
        Self::from(code.to_string())
    }
}

impl std::fmt::Display for RemoteToolCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::fmt::Debug for RemoteToolCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.as_str(), f)
    }
}

impl Serialize for RemoteToolCode {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// Stable decision-request and channel refusal codes shared by all transports.
/// Deserialized where a refusal crosses a process boundary intact (a plugin
/// backend's host route).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DecisionRefusalCode {
    /// No registration covers this caller and channel.
    ChannelNotRegistered,
    /// The registration exists but was revoked before submission.
    ChannelRevoked,
    /// The caller's principal is outside the channel's allowed callers.
    CallerNotAllowed,
    /// The transport omitted the sender or supplied one outside the channel's allowlist.
    SenderNotAllowed,
    /// The transport's forwarded authentication results failed the channel's checks.
    AuthenticationFailed,
    /// The supplied raw message failed the required DKIM checks.
    DkimVerificationFailed,
    /// The DKIM verifier could not decide. The same submission may be retried.
    DkimVerificationUnavailable,
    /// Channel policy requires a verifiable raw message.
    DkimVerificationRequired,
    /// The raw message exceeds the verification input limit.
    RawMessageTooLarge,
    /// The token cannot authorize this submission.
    TokenInvalid,
    /// The one-time token was already redeemed.
    TokenConsumed,
    /// The request's answer window has ended.
    RequestExpired,
    /// A newer decision request superseded this one.
    RequestSuperseded,
    /// The proposed answer is outside the request's recorded options.
    AnswerNotAllowed,
    /// The owner could not find the referenced decision request.
    RequestNotFound,
    /// The decision is already resolved or otherwise cannot accept this answer.
    AnswerNotApplicable,
    /// The answer would merge a delivery that has a held task, or whose tasks
    /// could not be read. Nothing was merged.
    DeliveryTaskHeld,
    /// Decision-channel submissions are disabled by configuration.
    DecisionChannelDisabled,
    /// The plugin is unavailable on this host or in this workspace.
    PluginUnavailable,
    /// This runtime does not own coordination writes for the task.
    HostNotOwner,
    /// A council member's ballot text names a crew, model or provider.
    SeatIdentityInText,
}

impl DecisionRefusalCode {
    /// The protocol name exposed as the CLI and MCP structured error code.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ChannelNotRegistered => "channel_not_registered",
            Self::ChannelRevoked => "channel_revoked",
            Self::CallerNotAllowed => "caller_not_allowed",
            Self::SenderNotAllowed => "sender_not_allowed",
            Self::AuthenticationFailed => "authentication_failed",
            Self::DkimVerificationFailed => "dkim_verification_failed",
            Self::DkimVerificationUnavailable => "dkim_verification_unavailable",
            Self::DkimVerificationRequired => "dkim_verification_required",
            Self::RawMessageTooLarge => "raw_message_too_large",
            Self::TokenInvalid => "token_invalid",
            Self::TokenConsumed => "token_consumed",
            Self::RequestExpired => "request_expired",
            Self::RequestSuperseded => "request_superseded",
            Self::AnswerNotAllowed => "answer_not_allowed",
            Self::RequestNotFound => "request_not_found",
            Self::AnswerNotApplicable => "answer_not_applicable",
            Self::DeliveryTaskHeld => "delivery_task_held",
            Self::DecisionChannelDisabled => "decision_channel_disabled",
            Self::PluginUnavailable => "plugin_unavailable",
            Self::HostNotOwner => "host_not_owner",
            Self::SeatIdentityInText => "seat_identity_in_text",
        }
    }

    /// Whether the same submission can be retried unchanged after a verifier outage.
    pub fn is_retryable(self) -> bool {
        matches!(self, Self::DkimVerificationUnavailable)
    }

    /// Whether this refusal retains the policy-denial audit classification.
    pub fn is_policy_denial(self) -> bool {
        matches!(
            self,
            Self::ChannelNotRegistered
                | Self::ChannelRevoked
                | Self::CallerNotAllowed
                | Self::SenderNotAllowed
                | Self::AuthenticationFailed
                | Self::DkimVerificationFailed
                | Self::DkimVerificationRequired
                | Self::TokenInvalid
                | Self::DecisionChannelDisabled
                | Self::PluginUnavailable
                | Self::HostNotOwner
                | Self::SeatIdentityInText
        )
    }
}

impl std::fmt::Display for DecisionRefusalCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Stable fleet-notice refusal codes shared by every transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeRefusalCode {
    /// The service could not establish the poster's identity.
    PosterUnidentified,
    /// The poster is outside the authority for the requested notice scope.
    ScopeRefused,
    /// This caller cannot post the requested kind of notice.
    KindRefused,
    /// The post lacks the required evidence or task reference.
    EvidenceRequired,
    /// The requested expiry outlasts the allowed notice lifetime.
    ExpiryExceedsCap,
    /// The requested expiry is too early or is fixed by the notice's authority.
    ExpiryInvalid,
    /// The applicable notice limit has been reached.
    LimitExceeded,
    /// The caller cannot close the existing notice.
    CloseRefused,
    /// No notice matched the requested identity in scope.
    NotFound,
    /// A submitted field failed notice validation.
    InvalidField,
}

impl NoticeRefusalCode {
    /// The protocol name exposed as the CLI and MCP structured error code.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PosterUnidentified => "notice_poster_unidentified",
            Self::ScopeRefused => "notice_scope_refused",
            Self::KindRefused => "notice_kind_refused",
            Self::EvidenceRequired => "notice_evidence_required",
            Self::ExpiryExceedsCap => "notice_expiry_exceeds_cap",
            Self::ExpiryInvalid => "notice_expiry_invalid",
            Self::LimitExceeded => "notice_limit_exceeded",
            Self::CloseRefused => "notice_close_refused",
            Self::NotFound => "notice_not_found",
            Self::InvalidField => "notice_invalid_field",
        }
    }

    /// Whether the refusal is an authority decision rather than bad input.
    pub fn is_policy_denial(self) -> bool {
        matches!(
            self,
            Self::PosterUnidentified
                | Self::ScopeRefused
                | Self::KindRefused
                | Self::EvidenceRequired
                | Self::ExpiryExceedsCap
                | Self::LimitExceeded
                | Self::CloseRefused
        )
    }
}

impl std::fmt::Display for NoticeRefusalCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Stable refusal codes of an explicit task-pilot submission, carried by
/// [`crate::OrbitError::TaskPilotRefused`] and reported unchanged by every
/// transport (CLI, MCP, remote and HTTP).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskPilotRefusalCode {
    /// The task is not `proposed` or `backlog`.
    UnsupportedStatus,
    /// The task is assigned to a human crew.
    HumanCrew,
    /// A live pilot run already holds the task.
    AlreadyRunning,
    /// A live delivery run carries the task.
    DeliveryRunning,
    /// This checkout is a replica; the owner machine pilots.
    ReplicaCheckout,
    /// The task is tagged `no-pilot` (or `no-diff-expected` / `no-diff-needed`
    /// in a `task_pilot` routine run), so only a forced request pilots it.
    NoDiffTask,
}

impl TaskPilotRefusalCode {
    /// The protocol name exposed as the structured error code.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UnsupportedStatus => "task_pilot_unsupported_status",
            Self::HumanCrew => "task_pilot_human_crew",
            Self::AlreadyRunning => "task_pilot_already_running",
            Self::DeliveryRunning => "task_pilot_delivery_running",
            Self::ReplicaCheckout => "task_pilot_replica_checkout",
            Self::NoDiffTask => "task_pilot_no_diff_task",
        }
    }
}

impl std::fmt::Display for TaskPilotRefusalCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Stable refusal codes of an owner-issued run binding, carried by
/// [`crate::OrbitError::RunBindingRefused`] and reported unchanged by every
/// transport. Each is an authority decision: issuance refuses the dispatch,
/// and a bound run's call to the binding's plugin is refused rather than
/// served as an unbound call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunBindingRefusalCode {
    /// The dispatcher is not one the owner config lets issue the binding,
    /// or the binding was supplied through a path that cannot issue one.
    DispatchUnauthorized,
    /// The owner config declares no binding by that name.
    Unknown,
    /// The binding is declared for another workspace.
    WorkspaceMismatch,
    /// The binding's `expires_at` has passed.
    Expired,
    /// The binding's definition or the role definition it names changed
    /// since the run was issued the binding.
    RevisionChanged,
    /// The binding record, the definition it was issued from, or the role
    /// definition that definition names is missing or unreadable.
    Missing,
    /// The run the binding was issued to has ended.
    RunEnded,
}

impl RunBindingRefusalCode {
    /// The protocol name exposed as the structured error code.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DispatchUnauthorized => "run_binding_dispatch_unauthorized",
            Self::Unknown => "run_binding_unknown",
            Self::WorkspaceMismatch => "run_binding_workspace_mismatch",
            Self::Expired => "run_binding_expired",
            Self::RevisionChanged => "run_binding_revision_changed",
            Self::Missing => "run_binding_missing",
            Self::RunEnded => "run_binding_run_ended",
        }
    }
}

impl std::fmt::Display for RunBindingRefusalCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why a source-repair requeue refused the run it would repair, carried by
/// [`crate::OrbitError::SourceRepairRunStateRefused`].
///
/// Both reasons describe the run's state, not the pull request's checks, so
/// requeuing again cannot succeed until the run changes or is discarded. The
/// producer that decides the refusal attaches the reason; consumers never
/// read it from the rendered message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceRepairRunStateRefusal {
    /// The delivery is still running, or its record says it ended but its
    /// worker is not conclusively gone.
    StillRunning,
    /// The run is terminal but is not a conclusively stopped failed delivery
    /// or review-decision hold (or, for a pipeline publication, a stopped
    /// cancelled or succeeded delivery).
    NotStoppedFailed,
}

/// A named source-repair authority refusal, carried by
/// [`crate::OrbitError::SourceRepairAuthorityRefused`].
///
/// The producer that decides the refusal attaches the code, so publication
/// diagnostics name it without reading the rendered error. Each code keeps the
/// exact text and error category its untyped predecessor reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceRepairAuthorityRefusal {
    /// The immutable publication admission differs from the bound one. Raised
    /// by the engine's publication check; reports as an execution failure.
    PublicationAdmissionChanged,
    /// A selector previously widened by the host was removed.
    HostSelectorRemoved,
    /// The host's recorded selector widening could not be read.
    HostWideningUnreadable,
    /// Rework permission or the policy bound at admission no longer authorizes publication.
    ReworkAuthorityChanged,
    /// Retaining the original inline publication requires its complete stopped lineage.
    InlineLineageMissing,
    /// A newer execution changed after the source was bound.
    SuccessorChanged,
    /// Ownership of the original checkpoint changed before application.
    CheckpointOwnerChanged,
    /// The evidence used to bind the repair source changed before application.
    SourceEvidenceChanged,
    /// The task's authorized intent changed after source binding.
    TaskMeaningChanged,
    /// The bound source, task, scope or reservation no longer agrees with current state.
    BindingChanged,
    /// The task's recorded repository or URL conflicts with the authenticated publication.
    PrAssociationRepositoryConflict,
    /// The task's recorded PR number conflicts with the authenticated publication.
    PrAssociationNumberConflict,
    /// The authenticated publication has no matching PR association on the task.
    PrAssociationMissing,
}

impl SourceRepairAuthorityRefusal {
    /// The static reason retained as a publication refusal's
    /// `authority_refusal` evidence. Persisted: never reword it.
    pub fn reason(self) -> &'static str {
        match self {
            Self::PublicationAdmissionChanged => "publication admission changed",
            Self::HostSelectorRemoved => "host-widened selector was removed",
            Self::HostWideningUnreadable => "unreadable host selector widening",
            Self::ReworkAuthorityChanged => {
                "publication requires unchanged explicit rework authority and current policy"
            }
            Self::InlineLineageMissing => {
                "kept inline publication requires its complete stopped lineage"
            }
            Self::SuccessorChanged => {
                "source, task, scope or reservation changed before source application: newer execution changed"
            }
            Self::CheckpointOwnerChanged => {
                "source, task, scope or reservation changed before source application: original checkpoint owner changed"
            }
            Self::SourceEvidenceChanged => {
                "source, task, scope or reservation changed before source application: source evidence changed"
            }
            Self::TaskMeaningChanged => {
                "source, task, scope or reservation changed before source application: task meaning changed"
            }
            Self::BindingChanged => {
                "source, task, scope or reservation changed before source application"
            }
            Self::PrAssociationRepositoryConflict => {
                "task PR association has a conflicting repository or URL"
            }
            Self::PrAssociationNumberConflict => "task PR association has a conflicting number",
            Self::PrAssociationMissing => {
                "task PR association is missing for the authenticated publication"
            }
        }
    }

    /// Whether this refusal reports as [`crate::OrbitError::Execution`]
    /// rather than [`crate::OrbitError::JobValidation`].
    pub fn reports_as_execution(self) -> bool {
        matches!(self, Self::PublicationAdmissionChanged)
    }

    /// The message of the untyped error this refusal reports as: the reason
    /// itself for an execution failure, otherwise the reason after the
    /// `source repair refused: ` prefix every job-validation refusal carries.
    pub fn message(self) -> String {
        if self.reports_as_execution() {
            self.reason().to_string()
        } else {
            format!("source repair refused: {}", self.reason())
        }
    }
}

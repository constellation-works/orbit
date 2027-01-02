use super::OrbitError;
use super::serde::*;
use crate::error::*;

impl OrbitError {
    /// Append a suffix to diagnostic text while preserving the error variant and structured fields.
    /// Variants without a diagnostic text slot are returned unchanged.
    pub fn with_message_suffix(self, suffix: &str) -> Self {
        match self {
            Self::InvalidInput(message) => Self::InvalidInput(format!("{message}{suffix}")),
            Self::InspectionCrewUnavailable(message) => {
                Self::InspectionCrewUnavailable(format!("{message}{suffix}"))
            }
            Self::ResidentCheckpointRefused(mut refusal) => {
                refusal.message.push_str(suffix);
                Self::ResidentCheckpointRefused(refusal)
            }
            Self::Execution(message) => Self::Execution(format!("{message}{suffix}")),
            Self::WorktreeMetadataUnavailable(message) => {
                Self::WorktreeMetadataUnavailable(format!("{message}{suffix}"))
            }
            Self::Store(message) => Self::Store(format!("{message}{suffix}")),
            Self::ArtifactPayloadAcknowledgedLost(message) => {
                Self::ArtifactPayloadAcknowledgedLost(format!("{message}{suffix}"))
            }
            Self::StoreWritableOpenOwed(message) => {
                Self::StoreWritableOpenOwed(format!("{message}{suffix}"))
            }
            Self::Io(message) => Self::Io(format!("{message}{suffix}")),
            Self::WorkspaceError(message) => Self::WorkspaceError(format!("{message}{suffix}")),
            Self::Migration(message) => Self::Migration(format!("{message}{suffix}")),
            Self::PolicyDenied(message) => Self::PolicyDenied(format!("{message}{suffix}")),
            Self::CapabilityDenied(message) => Self::CapabilityDenied(format!("{message}{suffix}")),
            Self::UnknownSelector(message) => Self::UnknownSelector(format!("{message}{suffix}")),
            Self::AmbiguousDestination(message) => {
                Self::AmbiguousDestination(format!("{message}{suffix}"))
            }
            Self::UnreachableDestination(message) => {
                Self::UnreachableDestination(format!("{message}{suffix}"))
            }
            Self::StaleRoute(message) => Self::StaleRoute(format!("{message}{suffix}")),
            Self::UnhealthyCheckout(message) => {
                Self::UnhealthyCheckout(format!("{message}{suffix}"))
            }
            Self::ToolNotOnThisHost(message) => {
                Self::ToolNotOnThisHost(format!("{message}{suffix}"))
            }
            Self::CapabilityRefused(message) => {
                Self::CapabilityRefused(format!("{message}{suffix}"))
            }
            Self::ProtocolSkew(message) => Self::ProtocolSkew(format!("{message}{suffix}")),
            Self::PluginBuildConsentRequired(message) => {
                Self::PluginBuildConsentRequired(format!("{message}{suffix}"))
            }
            Self::PluginBuildConsentUnavailable(message) => {
                Self::PluginBuildConsentUnavailable(format!("{message}{suffix}"))
            }
            Self::PluginBuildFetchUnsupported(message) => {
                Self::PluginBuildFetchUnsupported(format!("{message}{suffix}"))
            }
            Self::SkillValidation(message) => Self::SkillValidation(format!("{message}{suffix}")),
            Self::JobValidation(message) => Self::JobValidation(format!("{message}{suffix}")),
            Self::AgentProtocolViolation(message) => {
                Self::AgentProtocolViolation(format!("{message}{suffix}"))
            }
            Self::UnsupportedAgentProvider(message) => {
                Self::UnsupportedAgentProvider(format!("{message}{suffix}"))
            }
            Self::OwnerUnavailable(message) => Self::OwnerUnavailable(format!("{message}{suffix}")),
            Self::OwnerNegotiation(message) => Self::OwnerNegotiation(format!("{message}{suffix}")),
            Self::JobRunStateTransition(message) => {
                Self::JobRunStateTransition(format!("{message}{suffix}"))
            }
            Self::JobRunStartConflict(message) => {
                Self::JobRunStartConflict(format!("{message}{suffix}"))
            }
            Self::JobRunControlConflict(message) => {
                Self::JobRunControlConflict(format!("{message}{suffix}"))
            }
            Self::ClaimRefused { kind, message } => Self::ClaimRefused {
                kind,
                message: format!("{message}{suffix}"),
            },
            Self::NotFound { kind, id, guidance } => {
                let guidance = match guidance {
                    Some(existing) => format!("{existing}{suffix}"),
                    None => format!("{}{suffix}", default_not_found_guidance(kind, &id)),
                };
                Self::NotFound {
                    kind,
                    id,
                    guidance: Some(guidance),
                }
            }
            Self::InvalidInputDiagnostic {
                message,
                did_you_mean,
                unknown_config_key,
                unknown_crew,
            } => Self::InvalidInputDiagnostic {
                message: format!("{message}{suffix}"),
                did_you_mean,
                unknown_config_key,
                unknown_crew,
            },
            Self::HostRegistry { code, message } => Self::HostRegistry {
                code,
                message: format!("{message}{suffix}"),
            },
            Self::DecisionRefused { code, message } => Self::DecisionRefused {
                code,
                message: format!("{message}{suffix}"),
            },
            Self::SensitiveInput { field, reason } => Self::SensitiveInput {
                field,
                reason: format!("{reason}{suffix}"),
            },
            Self::OutcomeUnknown {
                mcp_call_id,
                message,
            } => Self::OutcomeUnknown {
                mcp_call_id,
                message: format!("{message}{suffix}"),
            },
            Self::CallKeyClaimed {
                reused,
                execution_id,
                message,
            } => Self::CallKeyClaimed {
                reused,
                execution_id,
                message: format!("{message}{suffix}"),
            },
            Self::RemoteTool {
                code,
                message,
                payload,
            } => Self::RemoteTool {
                code,
                message: format!("{message}{suffix}"),
                payload,
            },
            Self::DeliveryRefused {
                cause,
                refusal,
                message,
            } => Self::DeliveryRefused {
                cause,
                refusal,
                message: format!("{message}{suffix}"),
            },
            Self::ExecutionTimeout {
                timeout_ms,
                message,
            } => Self::ExecutionTimeout {
                timeout_ms,
                message: format!("{message}{suffix}"),
            },
            Self::ProcessTimeout { timeout_ms, detail } => Self::ProcessTimeout {
                timeout_ms,
                detail: format!("{detail}{suffix}"),
            },
            Self::WorkerContainmentUnavailable { reason } => Self::WorkerContainmentUnavailable {
                reason: format!("{reason}{suffix}"),
            },
            Self::RunProviderTeardownUnconfirmed { pid, reason } => {
                Self::RunProviderTeardownUnconfirmed {
                    pid,
                    reason: format!("{reason}{suffix}"),
                }
            }
            Self::TaskBundleCorrupt {
                task_id,
                path,
                reason,
                payload_fault,
            } => Self::TaskBundleCorrupt {
                task_id,
                path,
                reason: format!("{reason}{suffix}"),
                payload_fault,
            },
            Self::PreAdmissionSetupFailed(mut failure) => {
                failure.error = failure.error.with_message_suffix(suffix);
                Self::PreAdmissionSetupFailed(failure)
            }
            Self::DesktopWriteAccepted { task_id, reason } => Self::DesktopWriteAccepted {
                task_id,
                reason: format!("{reason}{suffix}"),
            },
            Self::SqliteContention(mut contention) => {
                contention.detail = format!("{}{suffix}", contention.detail);
                Self::SqliteContention(contention)
            }
            Self::StorageAccessDenied { layer, message } => Self::StorageAccessDenied {
                layer,
                message: format!("{message}{suffix}"),
            },
            Self::StorageLockBusy { layer, message } => Self::StorageLockBusy {
                layer,
                message: format!("{message}{suffix}"),
            },
            Self::GitObjectLinkEscape(message) => {
                Self::GitObjectLinkEscape(format!("{message}{suffix}"))
            }
            Self::CallbackWorkspaceOutsideSandbox(message) => {
                Self::CallbackWorkspaceOutsideSandbox(format!("{message}{suffix}"))
            }
            value @ Self::NoJobRuns => value,
            value @ Self::AuthorizationDenied(..) => value,
            value @ Self::NotReplicaCheckout { .. } => value,
            Self::NoticeRefused { code, message } => Self::NoticeRefused {
                code,
                message: format!("{message}{suffix}"),
            },
            Self::TaskPilotRefused { code, message } => Self::TaskPilotRefused {
                code,
                message: format!("{message}{suffix}"),
            },
            Self::RunBindingRefused { code, message } => Self::RunBindingRefused {
                code,
                message: format!("{message}{suffix}"),
            },
            value @ Self::PluginDisabledInWorkspace { .. } => value,
            value @ Self::PluginDisabledOnHost { .. } => value,
            value @ Self::RemoteArtifactUnavailable { .. } => value,
            value @ Self::ArtifactNotLocal { .. } => value,
            value @ Self::FrictionNotLocal(..) => value,
            Self::HostConfiguration {
                host,
                path,
                message,
            } => Self::HostConfiguration {
                host,
                path,
                message: format!("{message}{suffix}"),
            },
            Self::ForceOverridable(mut value) => {
                value.message.push_str(suffix);
                Self::ForceOverridable(value)
            }
            Self::ProviderModelAccessHold(message) => {
                Self::ProviderModelAccessHold(format!("{message}{suffix}"))
            }
            Self::FootprintUnavailable(message) => {
                Self::FootprintUnavailable(format!("{message}{suffix}"))
            }
            Self::SourceInspectionFetchTimeout(message) => {
                Self::SourceInspectionFetchTimeout(format!("{message}{suffix}"))
            }
            Self::UpgradeAdmissionRefused(mut value) => {
                value.message.push_str(suffix);
                Self::UpgradeAdmissionRefused(value)
            }
            value @ Self::CandidateAbsorbed(..) => value,
            Self::WorkflowEvidenceUnavailable(mut value) => {
                value.reason.push_str(suffix);
                Self::WorkflowEvidenceUnavailable(value)
            }
            value @ Self::GitDeadlineExhausted => value,
            value @ Self::PrReaderStatusOnly => value,
            Self::PrivateVcs(mut value) => {
                value.message.push_str(suffix);
                Self::PrivateVcs(value)
            }
            Self::ForgeUnavailable(mut value) => {
                value.message.push_str(suffix);
                Self::ForgeUnavailable(value)
            }
            value @ Self::RecoverableVcsConflict(..) => value,
            value @ Self::RunCancellationIncomplete { .. } => value,
            value @ Self::FileLockTimeout(..) => value,
            value @ Self::SystemIdentityTagDropped { .. } => value,
            value @ Self::DependencyNotDelivered(..) => value,
            value @ Self::ShipRunInFlight { .. } => value,
            value @ Self::PrForgeRemoteMissing { .. } => value,
            value @ Self::TaskScheduled { .. } => value,
            value @ Self::PullRequestMergeabilityUnknown { .. } => value,
            value @ Self::TaskCompletionLiveRun { .. } => value,
            value @ Self::TaskRevisionConflict { .. } => value,
            value @ Self::ResumeRunInFlight { .. } => value,
            value @ Self::TmpGcActiveRuns { .. } => value,
            value @ Self::WorkspaceClaimHeld(..) => value,
            value @ Self::WorkspaceRebindHostStoreRequired { .. } => value,
            value @ Self::SourceRepairAuthorityRefused(..) => value,
            Self::SourceRepairRunStateRefused { reason, message } => {
                Self::SourceRepairRunStateRefused {
                    reason,
                    message: format!("{message}{suffix}"),
                }
            }
            Self::SourceRepairOperatorDecisionRefused { message } => {
                Self::SourceRepairOperatorDecisionRefused {
                    message: format!("{message}{suffix}"),
                }
            }
            value @ Self::TaskDeliveryUnavailable(..) => value,
            value @ Self::UnknownWorkspaceSelector(..) => value,
            value @ Self::RequeueReasonRequired => value,
        }
    }

    /// Render task/run remedies using MCP tool names, falling back to operator
    /// guidance when no session surface is supplied. Explicit not-found
    /// guidance still takes precedence.
    pub fn mcp_error_message(&self) -> String {
        self.mcp_error_message_for_surface(McpErrorSurface::default())
    }

    /// Render task/run remedies against the tools this MCP session advertises
    /// and can execute. Explicit not-found guidance still takes precedence.
    pub fn mcp_error_message_for_surface(&self, surface: McpErrorSurface) -> String {
        match self {
            Self::NotFound {
                kind: NotFoundKind::Task,
                id,
                guidance: None,
            } => {
                let guidance = if surface.task_list {
                    "; see `orbit_task_list {}` for valid task IDs"
                } else {
                    "; ask an operator to list valid task IDs"
                };
                not_found_message(NotFoundKind::Task, id, Some(guidance))
            }
            Self::NotFound {
                kind: NotFoundKind::Friction,
                id,
                guidance: None,
            } => {
                let guidance = if surface.search {
                    "; see `orbit_search {\"kind\":\"friction\"}` for valid friction IDs"
                } else {
                    "; ask an operator to list valid friction IDs"
                };
                not_found_message(NotFoundKind::Friction, id, Some(guidance))
            }
            Self::NotFound {
                kind: NotFoundKind::Job,
                id,
                guidance: None,
            } => {
                let guidance = if surface.run_list {
                    "; see `orbit_run {\"action\":\"list\",\"view\":\"bounded\",\"include_catalog\":true,\"workspace\":\"<workspace>\"}` for valid job IDs"
                } else {
                    "; ask an operator to list valid job IDs"
                };
                not_found_message(NotFoundKind::Job, id, Some(guidance))
            }
            Self::NotFound {
                kind: NotFoundKind::JobRun,
                id,
                guidance: None,
            } => {
                let run_guidance = if surface.run_list {
                    "; see `orbit_run {\"action\":\"list\"}` for valid run IDs"
                } else {
                    "; ask an operator to check run history for valid run IDs"
                };
                let full_guidance;
                let guidance = if surface.task_show && orbit_types::task::is_valid_orb_task_id(id) {
                    let input = serde_json::json!({"id": id, "field": "delivery"});
                    full_guidance = format!(
                        "{run_guidance}, or use `orbit_task_show {input}` for a task's delivery run"
                    );
                    &full_guidance
                } else {
                    run_guidance
                };
                not_found_message(NotFoundKind::JobRun, id, Some(guidance))
            }
            Self::NotFound {
                kind: NotFoundKind::Workspace,
                id,
                guidance: None,
            } if id != "ws_unbound-data-dir" => {
                let guidance = if surface.workspace_list {
                    "; see `orbit_workspace_list {}` for registered workspaces"
                } else {
                    "; ask an operator to list registered workspaces"
                };
                not_found_message(NotFoundKind::Workspace, id, Some(guidance))
            }
            Self::NoticeRefused {
                code: code @ NoticeRefusalCode::NotFound,
                message,
            } => format!(
                "{code}: {}",
                super::guidance::rewrite_notice_not_found_for_mcp(message, surface)
            ),
            Self::InvalidInput(message) => {
                if let Some(rewritten) =
                    super::guidance::rewrite_invalid_input_for_mcp(message, surface)
                {
                    format!("invalid input: {rewritten}")
                } else {
                    self.to_string()
                }
            }
            Self::UnknownWorkspaceSelector(unknown) => {
                let list_guidance = if surface.workspace_list {
                    "call `orbit_workspace_list {}`"
                } else {
                    "ask an operator to list registered workspaces"
                };
                format!(
                    "invalid input: {}",
                    unknown.message_with_list_guidance(list_guidance)
                )
            }
            Self::TaskDeliveryUnavailable(task_id) => {
                if surface.task_show {
                    let input = serde_json::json!({"id": task_id});
                    format!(
                        "invalid input: {}",
                        task_delivery_unavailable_message(
                            task_id,
                            &format!("orbit_task_show {input}")
                        )
                    )
                } else {
                    format!(
                        "invalid input: no task delivery run in this workspace was submitted with task '{task_id}'; delivery evidence exists only for tasks submitted by a delivery run in this workspace — ask an operator to inspect the task instead"
                    )
                }
            }
            _ => self.to_string(),
        }
    }
}

/// Session-advertised recovery tools used when formatting MCP error remedies.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct McpErrorSurface {
    /// Session advertises and can execute `orbit_run` with `action: "list"`.
    pub run_list: bool,
    /// Session advertises and can execute `orbit_task_show`.
    pub task_show: bool,
    /// Session advertises and can execute `orbit_task_list`.
    pub task_list: bool,
    /// Session advertises and can execute `orbit_search`.
    pub search: bool,
    /// Session advertises and can execute `orbit_workspace_list`.
    pub workspace_list: bool,
    /// Session advertises and can execute `orbit_auto_task` with `action: "list"`.
    pub auto_task_list: bool,
    /// Session advertises and can execute `orbit_notice_list`.
    pub notice_list: bool,
    /// Session advertises and can execute `orbit_experiment_list`.
    pub experiment_list: bool,
    /// Session advertises and can execute `orbit_routine_control`.
    pub routine_control: bool,
}

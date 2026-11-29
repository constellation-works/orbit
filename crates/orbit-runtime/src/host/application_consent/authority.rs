//! Operator consent, revocation and lifecycle audit.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::governance::authorization::{
    CallerCapabilities, CallerEnvelope, agent_context_declared,
};
use orbit_common::security::application_credential::ApplicationCredential;
use orbit_store::contract::ApplicationConsentRecord;
use orbit_types::tool::{
    ApplicationConsent, ApplicationConsentRequest, ApplicationInvocation, McpCapability,
    ToolSessionContext,
};
use std::path::Path;

use super::validation::{OperationRole, validate_consent_request_v2};
use crate::RuntimeKernel;

impl RuntimeKernel {
    /// File-backed CLI adapter. A provisioning failure revokes the unusable
    /// mint; no credential is printed, even when an output path already exists.
    pub fn provision_application_from_file(
        &self,
        input: &Path,
        output: &Path,
        replaces: Option<&str>,
    ) -> Result<ApplicationConsent, OrbitError> {
        use std::io::Read;
        let mut raw = Vec::new();
        std::fs::File::open(input)?
            .take(1024 * 1024 + 1)
            .read_to_end(&mut raw)?;
        if raw.len() > 1024 * 1024 {
            return Err(OrbitError::InvalidInput(
                "application consent request exceeds 1 MiB".into(),
            ));
        }
        let request = serde_json::from_slice(&raw).map_err(|error| {
            OrbitError::InvalidInput(format!(
                "application consent request {} is not valid JSON: {error}",
                input.display()
            ))
        })?;
        let (consent, credential) =
            self.consent_application(request, &ToolSessionContext::default(), replaces)?;
        if let Err(error) = credential.provision(output) {
            self.revoke_application(&consent.consent_id, &ToolSessionContext::default())?;
            return Err(error);
        }
        Ok(consent)
    }

    /// Operator-only, one-time mint result. Provision it with
    /// `ApplicationCredential::provision`, never serialize or log it.
    pub fn consent_application(
        &self,
        request: ApplicationConsentRequest,
        session: &ToolSessionContext,
        replaces: Option<&str>,
    ) -> Result<(ApplicationConsent, ApplicationCredential), OrbitError> {
        if !cfg!(unix) {
            return Err(OrbitError::CapabilityDenied("application sessions require Unix inherited descriptors and private file permissions".into()));
        }
        // An agent cannot turn a trusted API or an operator environment into
        // application authority. Plugin callbacks cannot administer consent.
        let caller =
            CallerCapabilities::resolve(&CallerEnvelope::from_process_env(self.env(), session));
        if agent_context_declared(self.env()) {
            return Err(OrbitError::CapabilityDenied(format!(
                "application consent for {:?} refused: agent context declared",
                request.application_id
            )));
        }
        if session.application.is_some() {
            return Err(OrbitError::CapabilityDenied(format!(
                "application consent for {:?} refused: application session active",
                request.application_id
            )));
        }
        if !caller.grants().contains(&McpCapability::Operator) {
            return Err(OrbitError::CapabilityDenied(format!(
                "application consent for {:?} refused: caller lacks Operator grant",
                request.application_id
            )));
        }
        if orbit_tools::plugin::resolve_plugin_callback(self.env(), &self.global_root())?.is_some()
        {
            return Err(OrbitError::CapabilityDenied(format!(
                "application consent for {:?} refused: plugin callback active",
                request.application_id
            )));
        }
        if request.application_id.is_empty() {
            return Err(OrbitError::InvalidInput(
                "application_id is empty; provide an id of 1..128 bytes".into(),
            ));
        }
        if request.application_id.len() > 128 {
            return Err(OrbitError::InvalidInput(format!(
                "application_id is {} bytes; the limit is 128",
                request.application_id.len()
            )));
        }
        if !request
            .application_id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
        {
            return Err(OrbitError::InvalidInput(format!(
                "application_id {:?} contains invalid characters; use ASCII letters, digits, '-', '_' or '.'",
                request.application_id
            )));
        }
        if request.expires_at <= Utc::now() {
            return Err(OrbitError::InvalidInput(format!(
                "expires_at {} is not in the future; choose a future expiry",
                request.expires_at
            )));
        }
        if request.scopes.is_empty() {
            return Err(OrbitError::InvalidInput(
                "scopes is empty; provide 1..64 scopes".into(),
            ));
        }
        if request.scopes.len() > 64 {
            return Err(OrbitError::InvalidInput(format!(
                "scopes has {} entries; the limit is 64",
                request.scopes.len()
            )));
        }
        let schema_version = request.schema_version();
        if schema_version == orbit_types::tool::APPLICATION_CONSENT_SCHEMA_V1
            && serde_json::to_vec(&request)
                .map_err(|error| {
                    OrbitError::Execution(format!(
                        "failed to serialize application consent request: {error}"
                    ))
                })?
                .len()
                > 4096
        {
            return Err(OrbitError::InvalidInput(
                "application consent exceeds the 4 KiB session scope budget".into(),
            ));
        }
        validate_consent_request_v2(
            &request,
            super::validation::APPLICATION_CONSENT_MAX_DAYS,
            Utc::now(),
        )?;
        for scope in &request.scopes {
            self.validate_application_operation(&scope.operation, OperationRole::Entry)?;
            if !scope.callbacks.is_empty() && scope.operation.plugin.is_none() {
                return Err(OrbitError::InvalidInput(
                    "only plugin calls may have completion callbacks".into(),
                ));
            }
            for callback in &scope.callbacks {
                if callback.plugin.is_some()
                    || self
                        .tool_registry()
                        .plugin_binding(&callback.tool)
                        .is_some()
                {
                    return Err(OrbitError::InvalidInput(
                        "completion callbacks must be supported built-in application operations"
                            .into(),
                    ));
                }
                self.validate_application_operation(
                    callback,
                    OperationRole::Callback {
                        entry: &scope.operation,
                    },
                )?;
            }
        }
        let credential = ApplicationCredential::mint()?;
        let consent = ApplicationConsent {
            schema_version,
            consent_id: credential.consent_id().into(),
            application_id: request.application_id,
            workspace_id: self.workspace_id()?,
            workspace_root: self
                .paths()
                .repo_root
                .canonicalize()?
                .to_string_lossy()
                .into_owned(),
            consented_by: self.actor().label.clone(),
            consent_provenance: caller.provenance().to_string(),
            consented_at: Utc::now(),
            expires_at: request.expires_at,
            scopes: request.scopes,
        };
        let record = ApplicationConsentRecord {
            consent: consent.clone(),
            fingerprint: credential.fingerprint(),
            revoked: false,
        };
        let consent_json = serde_json::to_value(&consent).map_err(|error| {
            OrbitError::Execution(format!("failed to serialize application consent: {error}"))
        })?;
        if orbit_common::security::redaction::redact_sensitive_env_json(consent_json.clone())
            != consent_json
        {
            return Err(OrbitError::InvalidInput(
                "application consent must not contain credential values".into(),
            ));
        }
        // A protected witness prevents a writable SQLite row from creating
        // authority. Both halves must agree, including the secret fingerprint.
        if let Some(id) = replaces {
            self.revoke_application(id, session)?;
        }
        self.sqlite_store()?
            .write(|tx| tx.application_consent().put(&record))?;
        self.write_application_witness(&record)?;
        self.audit_application_lifecycle(
            &consent,
            if replaces.is_some() {
                "rotate"
            } else {
                "consent"
            },
        )?;
        Ok((consent, credential))
    }

    /// Revoke the consent and all callbacks already minted from it. In-flight
    /// mutations cannot be rolled back; the next admission always rechecks.
    pub fn revoke_application(
        &self,
        id: &str,
        session: &ToolSessionContext,
    ) -> Result<(), OrbitError> {
        let caller =
            CallerCapabilities::resolve(&CallerEnvelope::from_process_env(self.env(), session));
        if agent_context_declared(self.env()) {
            return Err(OrbitError::CapabilityDenied(format!(
                "cannot revoke application consent {id}: agent context is declared; use a host operator session"
            )));
        }
        if session.application.is_some() {
            return Err(OrbitError::CapabilityDenied(format!(
                "cannot revoke application consent {id}: an application session is active; use a host operator session"
            )));
        }
        if !caller.grants().contains(&McpCapability::Operator) {
            return Err(OrbitError::CapabilityDenied(format!(
                "cannot revoke application consent {id}: caller lacks the Operator grant; use a host operator session"
            )));
        }
        if orbit_tools::plugin::resolve_plugin_callback(self.env(), &self.global_root())?.is_some()
        {
            return Err(OrbitError::CapabilityDenied(format!(
                "cannot revoke application consent {id}: a plugin callback is active; use a host operator session"
            )));
        }
        let store = self.sqlite_store()?;
        let workspace_id = self.workspace_id()?;
        let record = store
            .read()?
            .application_consent()
            .get(id)?
            .ok_or_else(|| OrbitError::CapabilityDenied("unknown application consent".into()))?;
        if record.consent.workspace_id != workspace_id {
            return Err(OrbitError::CapabilityDenied(
                "application consent belongs to another workspace".into(),
            ));
        }
        let path = self.application_witness_path(id)?;
        match std::fs::remove_file(&path) {
            Ok(()) => {
                let parent = path.parent().ok_or_else(|| {
                    OrbitError::Execution("application consent directory is missing".into())
                })?;
                orbit_common::fs::io::sync_parent_dir(&std::fs::File::open(parent)?)?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        store.write(|tx| {
            if !tx.application_consent().mark_revoked(id, &workspace_id)? {
                return Err(OrbitError::CapabilityDenied(format!(
                    "no consent row was revoked for application consent {id} in workspace {workspace_id}"
                )));
            }
            Ok(())
        })?;
        self.audit_application_lifecycle(&record.consent, "revoke")
    }

    fn audit_application_lifecycle(
        &self,
        consent: &ApplicationConsent,
        action: &str,
    ) -> Result<(), OrbitError> {
        use orbit_store::contract::{AuditEventInsertParams, AuditInvocationFields};
        let invocation = ApplicationInvocation::new(consent.clone(), 0, false);
        self.record_audit_event_with_invocation(
            &AuditEventInsertParams {
                execution_id: orbit_common::observability::audit_id::audit_execution_id(
                    "application",
                ),
                command: "application".into(),
                subcommand: Some(action.into()),
                tool_name: None,
                target_type: Some("application_consent".into()),
                target_id: Some(consent.consent_id.clone()),
                role: self.actor().audit_role().into(),
                status: orbit_types::telemetry::AuditEventStatus::Success,
                exit_code: 0,
                duration_ms: 1,
                working_directory: self.paths().repo_root.to_string_lossy().into_owned(),
                arguments_json: None,
                stdout_truncated: None,
                stderr_truncated: None,
                error_message: None,
                host: None,
                pid: std::process::id(),
                session_id: None,
                workspace_id: Some(consent.workspace_id.clone()),
                caller_machine_id: None,
                caller_machine_name: None,
                process_machine_id: None,
                process_machine_name: None,
                transport: None,
                effective_capabilities: Default::default(),
                origin_session_id: None,
                mcp_call_id: None,
                lease_id: None,
                task_id: None,
                job_run_id: None,
                activity_id: None,
                step_index: None,
            },
            AuditInvocationFields {
                application: Some(&invocation),
                ..Default::default()
            },
        )
    }
}

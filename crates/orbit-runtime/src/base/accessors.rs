use chrono::Utc;
use orbit_common::OrbitError;
use orbit_types::record::{Audit, OrbitEvent};
use orbit_types::workflow::ShipMode;
use serde_json::Value;
use std::path::Path;
use std::path::PathBuf;

use super::event::EventLog;
use crate::base::Base;
use crate::base::binding::WorkspaceRuntimeBinding;
use crate::base::config::validated_runtime_config_path;

impl Base {
    pub fn actor_label(&self) -> &str {
        self.actor().label.as_str()
    }

    pub fn policy_engine(&self) -> &orbit_policy::PolicyEngine {
        self.policy()
    }

    /// The immutable environment supplied by composition.
    pub fn env(&self) -> &orbit_common::EnvSnapshot {
        &self.env
    }

    /// The process that owns this runtime's stores, when this one does not.
    pub fn store_host(&self) -> Option<&super::StoreHost> {
        self.store_host.as_ref()
    }

    /// Whether the composition layer opened this runtime for a workspace the
    /// caller named explicitly, rather than one discovered from the cwd.
    pub fn workspace_explicitly_selected(&self) -> bool {
        self.workspace_explicitly_selected
    }

    pub fn data_root_path(&self) -> &Path {
        self.shared_root_path()
    }

    /// The observation clock override for deterministic CI-failure filing.
    pub fn ci_failure_time(&self) -> Option<chrono::DateTime<chrono::Utc>> {
        self.ci_failure_time
    }

    /// The in-process session event log.
    pub fn event_log(&self) -> &EventLog {
        &self.event_log
    }
}

impl crate::Base {
    /// Record that this runtime's workspace was explicitly selected. Only
    /// the composition layer that resolved a selector may set this.
    pub fn with_workspace_explicitly_selected(mut self, selected: bool) -> Self {
        self.workspace_explicitly_selected = selected;
        self
    }
}

impl Base {
    pub fn data_root(&self) -> PathBuf {
        self.shared_root()
    }

    /// Higher-level workspace metadata used to construct this runtime, when
    /// the caller supplied an authoritative binding.
    pub fn workspace_runtime_binding(&self) -> Option<&WorkspaceRuntimeBinding> {
        self.workspace_binding.as_deref()
    }

    /// Ship mode an unattended drain delivers in.
    ///
    /// The bound workspace's mode, or [`ShipMode::Local`] when this runtime
    /// has no workspace binding. Automatic admission, readiness and
    /// `orbit doctor` share this so they cannot disagree with the drain about
    /// a local-only route [ORB-14168].
    pub fn automatic_delivery_ship_mode(&self) -> ShipMode {
        self.workspace_runtime_binding()
            .map_or(ShipMode::Local, |binding| binding.ship_mode)
    }

    /// Short label naming this runtime's workspace in a refusal: the
    /// checkout directory's name, never an internal id.
    pub fn workspace_label(&self) -> String {
        let repo_root = self
            .workspace_binding
            .as_deref()
            .map_or(self.paths().repo_root.as_path(), |binding| {
                binding.repo_root.as_path()
            });
        repo_root.file_name().map_or_else(
            || repo_root.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        )
    }

    /// Returns the effective `config.toml` path.
    ///
    /// Workspace config replaces global if present; a genuinely missing
    /// workspace config falls back to global. Rejected workspace entries and
    /// inspection failures remain visible to the caller instead of silently
    /// changing precedence. This pathname records selection only; readers must
    /// still open the file through a race-safe boundary.
    pub fn config_path(&self) -> Result<PathBuf, OrbitError> {
        validated_runtime_config_path(self)
    }

    pub fn persistence_config_json(&self) -> Value {
        self.persistence().as_json_value()
    }
}

impl crate::Base {
    /// Returns at most `limit` recent in-process session events, newest first.
    /// The log retains only the newest
    /// [`event::SESSION_EVENT_CAPACITY`](crate::base::event::SESSION_EVENT_CAPACITY) events;
    /// session IDs remain stable when older events are discarded. Only returned events are cloned.
    /// The log is empty at startup and discarded on exit. For the persistent CLI audit log,
    /// see `app::audit::list_audit_events`.
    pub fn list_session_events(&self, limit: usize) -> Result<Vec<Audit>, OrbitError> {
        let audits = self
            .event_log
            .recent(limit)
            .into_iter()
            .map(|(id, event)| orbit_event_to_audit(id, event))
            .collect();
        Ok(audits)
    }
}

impl Base {
    /// Whether an entry exists at the configured lexical search index path.
    ///
    /// Inspect the entry without following a final symlink so a dangling or
    /// looping index symlink is not mistaken for an absent index. Inspection
    /// errors for parent components remain visible to the caller.
    pub fn search_index_file_exists(&self) -> Result<bool, OrbitError> {
        let path = &self.persistence().semantic_db;
        match std::fs::symlink_metadata(path) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(OrbitError::Io(format!(
                "cannot inspect search index path {}: {error}",
                path.display()
            ))),
        }
    }
}

fn orbit_event_to_audit(id: i64, event: OrbitEvent) -> Audit {
    let payload = serde_json::to_value(&event).unwrap_or(Value::Null);
    let event_type = payload
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("Unknown")
        .to_string();

    Audit {
        id,
        event_type: event_type.clone(),
        payload,
        message: event_type,
        created_at: Utc::now(),
    }
}

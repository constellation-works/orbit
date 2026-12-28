//! Attribution recorded by Orbit at a mutation or run admission boundary.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecordActorKind {
    Human,
    AgentSession,
    JobRun,
    Routine,
    Unknown,
}

/// Who made a write. These facts describe the caller and grant no authority.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RecordActor {
    pub actor_kind: RecordActorKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formation_room: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routine: Option<String>,
    /// Operating system user recorded as a detail when a caller had no
    /// terminal and no name (`unidentified`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_user: Option<String>,
    /// The write route recorded with the actor. Task comment projections expose
    /// it separately from actor identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_surface: Option<crate::task::TaskWriteSurface>,
    /// The caller recorded by the write boundary. Task comment projections
    /// expose it separately from actor identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_caller: Option<String>,
}

impl RecordActor {
    pub fn new(actor_kind: RecordActorKind, label: impl Into<String>) -> Self {
        Self {
            actor_kind,
            label: label.into(),
            session_id: None,
            formation_room: None,
            seat: None,
            job_run_id: None,
            task_id: None,
            crew: None,
            provider: None,
            model: None,
            routine: None,
            os_user: None,
            write_surface: None,
            write_caller: None,
        }
    }
}

impl std::fmt::Display for RecordActor {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.formation_room, &self.seat) {
            (Some(room), Some(seat)) => write!(out, "{room} / {seat}")?,
            (Some(value), None) | (None, Some(value)) => out.write_str(value)?,
            (None, None) => out.write_str(&self.label)?,
        }
        for value in [&self.crew, &self.provider, &self.model]
            .into_iter()
            .flatten()
        {
            write!(out, " · {value}")?;
        }
        if let Some(session) = &self.session_id {
            write!(out, " · session {session}")?;
        }
        if let Some(run) = &self.job_run_id {
            write!(out, " · {run}")?;
        }
        if let Some(task) = &self.task_id {
            write!(out, " · {task}")?;
        }
        if let Some(os_user) = &self.os_user {
            write!(out, " · os user {os_user}")?;
        }
        Ok(())
    }
}

//! The child processes of shell and script steps that a run's audit trail
//! still has open.

use orbit_common::OrbitError;
use orbit_store::V2AuditEventFilter;
use orbit_types::workflow::activity_job::{V2AuditEvent, V2AuditEventKind};

use crate::stored::Stored;

const PAGE_SIZE: usize = 500;

/// A step's child whose end the trail does not record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenStepProcess {
    pub pid: u32,
    pub pid_start_time: Option<String>,
}

impl Stored {
    /// The step children of `run_id` with no recorded end, oldest first.
    /// Whether one is still running is the caller's question.
    ///
    /// # Errors
    /// Fails when the trail or one of its records cannot be read: a caller
    /// that stops these processes must not take that for "none".
    pub fn open_step_processes(&self, run_id: &str) -> Result<Vec<OpenStepProcess>, OrbitError> {
        let mut rows = Vec::new();
        loop {
            let page = self.list_v2_audit_events(V2AuditEventFilter {
                run_id: Some(run_id.to_string()),
                source: Some("v2_envelope".to_string()),
                body_kinds: vec![
                    "step_process_started".to_string(),
                    "step_process_finished".to_string(),
                ],
                limit: Some(PAGE_SIZE),
                offset: Some(rows.len()),
                ..Default::default()
            })?;
            let last = page.len() < PAGE_SIZE;
            rows.extend(page);
            if last {
                break;
            }
        }
        let mut open: Vec<OpenStepProcess> = Vec::new();
        // The store lists the newest first.
        for row in rows.iter().rev() {
            let event: V2AuditEvent = serde_json::from_str(&row.payload_json).map_err(|error| {
                OrbitError::Execution(format!("unreadable step process record: {error}"))
            })?;
            match event.kind {
                V2AuditEventKind::StepProcessStarted {
                    pid,
                    pid_start_time,
                } => open.push(OpenStepProcess {
                    pid,
                    pid_start_time,
                }),
                V2AuditEventKind::StepProcessFinished { pid } => {
                    if let Some(index) = open.iter().rposition(|process| process.pid == pid) {
                        open.remove(index);
                    }
                }
                _ => {}
            }
        }
        Ok(open)
    }
}

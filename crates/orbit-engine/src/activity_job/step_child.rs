//! The audit record of the child process a shell or script step runs in.

use orbit_common::process::identity::process_start_identity_token;
use orbit_types::workflow::activity_job::V2AuditEventKind;
use std::io;
use std::sync::Mutex;

use super::audit_writer::{V2AuditWriter, WriteError};

/// Records one step's child as open before it runs its program, and as
/// finished when this value is dropped, however the step ended. A cancel stops
/// the children it finds open, since the step's worker is gone by then.
pub(crate) struct StepProcessRecord<'a> {
    audit: &'a V2AuditWriter,
    /// The events the step runs under. The record is written on a helper
    /// thread, which has none of its own.
    parents: Vec<String>,
    open: Mutex<Option<u32>>,
    /// Why the last record failed.
    failure: Mutex<Option<String>>,
}

impl<'a> StepProcessRecord<'a> {
    pub(crate) fn new(audit: &'a V2AuditWriter) -> Result<Self, WriteError> {
        Ok(Self {
            audit,
            parents: audit.parent_stack_snapshot()?,
            open: Mutex::new(None),
            failure: Mutex::new(None),
        })
    }

    /// Record the child `pid`. An error means that no cancel could find it, so
    /// it must not run.
    pub(crate) fn record(&self, pid: u32) -> io::Result<()> {
        let stored = self.store(pid);
        *self
            .failure
            .lock()
            .unwrap_or_else(|failure| failure.into_inner()) = stored.as_ref().err().cloned();
        stored.map_err(io::Error::other)
    }

    fn store(&self, pid: u32) -> Result<(), String> {
        let _parents = self
            .audit
            .install_parent_stack(self.parents.clone())
            .map_err(|error| error.to_string())?;
        // A start that is tried again leaves its first child behind, ended.
        self.finish();
        self.audit
            .emit_stored(V2AuditEventKind::StepProcessStarted {
                pid,
                pid_start_time: process_start_identity_token(pid),
            })
            .map_err(|error| error.to_string())?;
        *self.open.lock().unwrap_or_else(|open| open.into_inner()) = Some(pid);
        Ok(())
    }

    fn finish(&self) {
        let open = self
            .open
            .lock()
            .unwrap_or_else(|open| open.into_inner())
            .take();
        if let Some(pid) = open {
            self.audit
                .emit_lossy(V2AuditEventKind::StepProcessFinished { pid });
        }
    }

    /// Close the record of a step that has ended. The error is that of a record
    /// that failed: the audit store was at fault then and not the step's
    /// program, which never ran, so another attempt may succeed.
    pub(crate) fn close(self) -> Result<(), String> {
        let failure = self
            .failure
            .lock()
            .unwrap_or_else(|failure| failure.into_inner())
            .take();
        match failure {
            Some(error) => Err(format!("the step's process was not recorded: {error}")),
            None => Ok(()),
        }
    }
}

impl Drop for StepProcessRecord<'_> {
    fn drop(&mut self) {
        self.finish();
    }
}

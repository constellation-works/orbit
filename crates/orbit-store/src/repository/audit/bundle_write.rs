//! The host store as the ledger of task bundle writes: it hands each write
//! its generation and, inside a reserved call, its prepared step, and keeps
//! the receipt that settles the step (see
//! `driver/file/task_bundle/bundle_io/commit/mod.rs`).
//!
//! Both are audit bookkeeping, written under a paused step frame, so they
//! are never recorded as a store commit of the call around them.

use orbit_common::OrbitError;
use std::panic::Location;

use crate::Store;
use crate::contract::{BundleWriteReceipt, PreparedBundleWrite};
use crate::driver::file::task_bundle::BundleWriteLedger;
use crate::driver::sqlite::commit_step::{self, AuditStepScope};

impl BundleWriteLedger for Store {
    fn prepare(
        &self,
        target: &str,
        code_path: &'static Location<'static>,
    ) -> Result<PreparedBundleWrite, OrbitError> {
        if self.is_read_only() {
            return Err(OrbitError::Store(format!(
                "task {target} cannot be written: this Orbit opened its host store read-only, \
                 so the write could not be recorded"
            )));
        }
        let execution_id = commit_step::current();
        let _bookkeeping = AuditStepScope::paused();
        let code_path = format!("{}:{}", code_path.file(), code_path.line());
        self.write(|tx| {
            tx.audit_step()
                .prepare_bundle_write(target, execution_id.as_deref(), &code_path)
        })
    }

    fn settle(&self, receipt: &BundleWriteReceipt<'_>) -> Result<(), OrbitError> {
        let _bookkeeping = AuditStepScope::paused();
        self.write(|tx| tx.audit_step().settle_bundle_write(receipt))
    }
}

//! The host store as the ledger of a reserved call's effects outside
//! Orbit's databases: a forge request, a call to a remote owner, a worker
//! run, a child process, a push. Each is recorded as a prepared step before
//! it is attempted, and its receipt, when one comes back, settles it.
//!
//! Both writes are audit bookkeeping, made under a paused step frame, so
//! they are never recorded as a store commit of the call around them. A
//! target or receipt is stored redacted and bounded, as error text on an
//! audit row is.

use orbit_common::OrbitError;
use std::panic::Location;

use crate::Store;
use crate::contract::{AuditEffect, AuditEffectReceipt, AuditStepRef};
use crate::driver::sqlite::commit_step::{self, AuditStepScope};

/// The longest target or receipt a step keeps, in characters.
const EFFECT_TEXT_LIMIT: usize = 400;

impl Store {
    /// Run `attempt`, the effect `effect` on `target`, for the reserved call
    /// on this thread, and record it.
    ///
    /// When this thread's step frame names a call whose reservation is in
    /// this store, the effect is first recorded as a prepared step, in its
    /// own transaction. A step that cannot be recorded refuses the effect:
    /// `attempt` never runs. `judge` then reads the attempt's result. Its
    /// receipt settles the step, and [`AuditEffectReceipt::Unknown`] leaves
    /// it prepared, so the call stays held for its owner to resolve. A
    /// receipt that cannot be stored leaves the step prepared too; an
    /// unknown is never stored as settled. With no such call, `attempt` runs
    /// and nothing is recorded.
    #[track_caller]
    pub fn run_audit_effect<T>(
        &self,
        effect: AuditEffect,
        target: &str,
        attempt: impl FnOnce() -> T,
        judge: impl FnOnce(&T) -> AuditEffectReceipt,
    ) -> Result<T, OrbitError> {
        let code_path = Location::caller();
        let step = self.prepare_audit_effect(effect, target, code_path)?;
        let result = attempt();
        if let Some(step) = step {
            let receipt = match judge(&result) {
                AuditEffectReceipt::Made(text) => AuditEffectReceipt::Made(recorded(&text)),
                AuditEffectReceipt::NotMade(text) => AuditEffectReceipt::NotMade(recorded(&text)),
                AuditEffectReceipt::Unknown => AuditEffectReceipt::Unknown,
            };
            if receipt != AuditEffectReceipt::Unknown {
                let _bookkeeping = AuditStepScope::paused();
                if let Err(error) =
                    self.write(|tx| tx.audit_step().settle_effect(&step, effect, &receipt))
                {
                    orbit_common::tracing::warn!(
                        target: "orbit.store.audit",
                        execution_id = %step.execution_id,
                        step = step.step,
                        effect = effect.as_str(),
                        %error,
                        "an effect's receipt was not stored; its step stays unknown",
                    );
                }
            }
        }
        Ok(result)
    }

    fn prepare_audit_effect(
        &self,
        effect: AuditEffect,
        target: &str,
        code_path: &Location<'_>,
    ) -> Result<Option<AuditStepRef>, OrbitError> {
        let Some(execution_id) = commit_step::current() else {
            return Ok(None);
        };
        let _bookkeeping = AuditStepScope::paused();
        if self.is_read_only() {
            let reserved_here = self
                .read()?
                .audit_reservation()
                .get(&execution_id)?
                .is_some();
            return if reserved_here {
                Err(OrbitError::Store(format!(
                    "{} on {target} was not attempted: this Orbit opened its host store \
                     read-only, so the effect could not be recorded",
                    effect.as_str()
                )))
            } else {
                Ok(None)
            };
        }
        let target = recorded(target);
        let code_path = format!("{}:{}", code_path.file(), code_path.line());
        self.write(|tx| {
            tx.audit_step()
                .prepare_effect(effect, &target, &execution_id, &code_path)
        })
    }
}

/// `text` as a step keeps it: redacted, then cut to [`EFFECT_TEXT_LIMIT`]
/// characters and marked when cut.
fn recorded(text: &str) -> String {
    let text = orbit_common::security::redaction::redact_all(text);
    match text.char_indices().nth(EFFECT_TEXT_LIMIT) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

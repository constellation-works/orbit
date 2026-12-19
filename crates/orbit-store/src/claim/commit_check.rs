//! Bind commit-time checks to the partition running the protocol.

use super::TaskCoordination;
use crate::boundary::CommitChecks;

pub(crate) const COMMIT_CHECKS: CommitChecks = CommitChecks {
    refuse_unscoped_claim_write: |boundary, id| {
        TaskCoordination { boundary }.refuse_unscoped_claim_write(id)
    },
    prepare_claim_evidence: |boundary, intent, bundle, evidence, binding, actor, effects| {
        TaskCoordination { boundary }
            .prepare_claim_evidence(intent, bundle, evidence, binding, actor, effects)
    },
    stamp_failure_revision: |boundary, event, rows, bundle, intent| {
        if event == Some("claim_failed") {
            TaskCoordination { boundary }.stamp_failure_revision(rows, bundle, intent)?;
        }
        Ok(())
    },
    apply_claim_evidence: |boundary, intent| {
        TaskCoordination { boundary }.apply_claim_evidence(intent)
    },
};

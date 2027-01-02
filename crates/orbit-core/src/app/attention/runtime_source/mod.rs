//! Observational runtime sources. Never use run listing/show or resume planners
//! here: those entry points may reconcile owners or recover coordination journals.

mod claim;
mod read;
mod run;

use chrono::{DateTime, Utc};
use orbit_common::governance::attention::cursor;
use orbit_store::contract::ClaimInspection;
use orbit_types::task::Task;
use orbit_types::tool::{
    AttentionHost, AttentionItem, AttentionKind, AttentionNext, AttentionSeverity,
    AttentionWorkspace,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use super::source::{attention_reason_parts, attention_task};
use crate::runtime::{Host, Run};

pub(super) use read::read_runtime_attention;

pub(super) const RUNTIME_KINDS: [AttentionKind; 3] = [
    AttentionKind::RunFailed,
    AttentionKind::RunStuck,
    AttentionKind::ClaimStale,
];

/// How the reader can call `orbit.drain.claims` in this workspace.
#[derive(Clone, Copy)]
pub(super) enum ClaimInspectionAccess {
    Operator,
    Resident,
}

impl ClaimInspectionAccess {
    fn command_prefix(self) -> &'static str {
        match self {
            Self::Operator => "ORBIT_OPERATOR=1 orbit",
            Self::Resident => "orbit",
        }
    }
}

pub(super) struct RuntimeAttention<'a> {
    pub(super) runtime: &'a Host,
    /// The same runtime as `runtime`, for the run page's failure-root read.
    run_rt: &'a Run,
    pub(super) workspace: &'a AttentionWorkspace,
    pub(super) host: &'a AttentionHost,
    pub(super) now: DateTime<Utc>,
    pub(super) tasks: BTreeMap<String, Task>,
    /// Run-referenced tasks outside the shared open slice whose registry
    /// status is terminal, so a failed run for a settled task stays
    /// suppressed as it was when this map held every task.
    terminal_tasks: BTreeSet<String>,
    pub(super) claims: Vec<ClaimInspection>,
    claim_inspection: Option<ClaimInspectionAccess>,
}

impl RuntimeAttention<'_> {
    pub(super) fn item(
        &self,
        kind: AttentionKind,
        refs: Value,
        since: DateTime<Utc>,
        reason: &str,
        detail: Value,
        next: AttentionNext,
    ) -> AttentionItem {
        let subject = if kind == AttentionKind::ClaimStale {
            json!({"claim_id": refs["claim_id"]})
        } else {
            refs.clone()
        };
        let task = refs["task_id"].as_str().and_then(|id| self.tasks.get(id));
        let (reason, reason_full) = attention_reason_parts(reason);
        AttentionItem {
            task: task.map(attention_task),
            reason_full,
            ..AttentionItem::new(
                cursor::attention_item_id(
                    kind,
                    &self.host.machine_id,
                    &self.workspace.id,
                    &subject,
                ),
                kind,
                (self.workspace.clone(), self.host.clone()),
                refs,
                reason,
                detail,
                next,
            )
            .with_age(since, self.now)
        }
    }

    pub(super) fn finish(
        &self,
        mut item: AttentionItem,
        state: Value,
        high: bool,
    ) -> AttentionItem {
        let aged = super::attention_age_bumps(item.age_seconds) >= 1;
        if high || aged {
            item.severity = AttentionSeverity::High;
        }
        item.fingerprint = cursor::attention_fingerprint(&item, state);
        item
    }
}

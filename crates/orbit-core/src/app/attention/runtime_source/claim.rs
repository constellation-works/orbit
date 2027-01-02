use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::ExecutionClaimPhase;
use orbit_types::task::TaskStatus;
use orbit_types::tool::{AttentionItem, AttentionKind, AttentionNext};
use orbit_types::workflow::UnmetCriteriaReport;
use serde_json::json;
use std::collections::BTreeSet;

use super::RuntimeAttention;
use crate::app::run;
use crate::app::task;

impl RuntimeAttention<'_> {
    pub(super) fn claim_items(&self) -> Result<Vec<AttentionItem>, OrbitError> {
        let mut items = Vec::new();
        for inspection in &self.claims {
            let claim = &inspection.claim;
            if !claim.phase.is_unsettled() {
                continue;
            }
            let mut diagnostics = BTreeSet::new();
            let expiry = parse_claim_time(&claim.reservation_expires_at)?;
            if expiry <= self.now {
                diagnostics.insert("reservation_expired");
            }
            if let Some(bound) = &inspection.bound_run {
                // Remote absence is not local absence. Never judge another
                // host's PID or missing run from the owner's local store.
                if bound.machine_id == self.host.machine_id {
                    match self
                        .runtime
                        .stored()
                        .stores()
                        .jobs()
                        .get_job_run(&bound.run_id)?
                    {
                        None => {
                            diagnostics.insert("bound_run_absent");
                        }
                        Some(run) if run.state.is_terminal() => {
                            diagnostics.insert("bound_run_terminal");
                        }
                        _ => {}
                    }
                }
            }
            if inspection.unresolved_merge_intent.is_some() {
                diagnostics.insert("unresolved_merge_intent");
            }
            if inspection.landing_invalidated {
                diagnostics.insert("landing_invalidated");
            }
            if diagnostics.is_empty() {
                continue;
            }
            if claim.phase == ExecutionClaimPhase::HandedOff
                && is_quiet_handed_off_diagnostics(&diagnostics)
                && self.handed_off_hold_explains_wait(&claim.task_id)
            {
                continue;
            }
            let claims_input = json!({
                "workspace": self.workspace.id,
                "task_id": claim.task_id,
                "state": "active",
            });
            let recover = AttentionNext {
                // Operator-only, except for a resident cycle holding
                // `recover` once the reservation expired with no live run.
                needs: vec![
                    "reason".into(),
                    "request_key".into(),
                    "expected_phase".into(),
                    "status".into(),
                ],
                also: self
                    .claim_inspection
                    .map(|access| {
                        AttentionNext::tool_call(
                            "Inspect current claims and their observed phases",
                            "orbit.drain.claims",
                            claims_input.clone(),
                            format!(
                                "{} --workspace '{}' tool run orbit.drain.claims --input '{}'",
                                access.command_prefix(),
                                self.workspace.id,
                                claims_input
                            ),
                        )
                    })
                    .into_iter()
                    .collect(),
                ..AttentionNext::tool_call(
                    "Recover the possibly stale claim after inspection (needs an operator, \
                     or a resident cycle with `recover` once the reservation expired and \
                     the claiming host reports no live run)",
                    "orbit.task.recover",
                    json!({
                        "action": "recover_claim",
                        "claim_id": claim.claim_id,
                        "workspace": self.workspace.id,
                    }),
                    format!(
                        "orbit --workspace '{}' task recover-claim {} \
                         --reason '<reason>' --request '<request_key>' \
                         --phase '<expected_phase>' --status '<status>'",
                        self.workspace.id, claim.claim_id
                    ),
                )
            };
            // A reservation can run out under a run that is still working, and
            // recovering the claim would discard that work.
            let live_run = if diagnostics.contains("reservation_expired") {
                self.live_bound_run(inspection)?
            } else {
                None
            };
            let next = match &live_run {
                Some(run) => {
                    let mut inspect = self.inspect_run_next(run);
                    inspect.also.extend(recover.also);
                    inspect
                }
                None => recover,
            };
            let mut refs = json!({"claim_id": claim.claim_id, "task_id": claim.task_id});
            if let Some(bound) = &inspection.bound_run {
                refs["run_id"] = json!(bound.run_id);
            }
            let reason = format!(
                "Claim possibly stale: {}",
                diagnostics.iter().copied().collect::<Vec<_>>().join(", ")
            );
            let reason = if live_run.is_some() {
                format!("{reason}; its run is still alive")
            } else {
                reason
            };
            let mut detail = json!({
                "phase": claim.phase,
                "diagnostics": diagnostics,
                "reservation_expires_at": claim.reservation_expires_at,
            });
            let mut state = json!({
                "claim_id": claim.claim_id,
                "phase": claim.phase,
                "diagnostics": diagnostics,
            });
            if live_run.is_some() {
                detail["run_alive"] = json!(true);
                state["run_alive"] = json!(true);
            }
            let item = self.item(
                AttentionKind::ClaimStale,
                refs,
                parse_claim_time(&inspection.updated_at)?,
                &reason,
                detail,
                next,
            );
            items.push(self.finish(item, state, true));
        }
        Ok(items)
    }

    /// True when a `handed_off` claim's task is in `review` and a current
    /// review hold (`completion_hold`, `delivery_hold` or
    /// `unmet_criteria_held`) already explains the wait via `review_waiting`.
    /// Read errors keep `claim_stale` visible rather than hiding a stuck claim.
    fn handed_off_hold_explains_wait(&self, task_id: &str) -> bool {
        if !self
            .tasks
            .get(task_id)
            .is_some_and(|task| task.status == TaskStatus::Review)
        {
            return false;
        }
        let row = match task::observe_listed_task_row(self.runtime.stored(), task_id) {
            Ok(Some(row)) => row,
            Ok(None) => return false,
            Err(error) => {
                tracing::warn!(
                    task_id,
                    %error,
                    "claim_stale kept visible: task history unreadable while checking review hold",
                );
                return false;
            }
        };
        if row.task.status != TaskStatus::Review {
            return false;
        }
        match run::current_review_hold(self.runtime.stored(), &row.task, &row.history) {
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    task_id,
                    %error,
                    "claim_stale kept visible: review hold unreadable",
                );
                return false;
            }
        }
        match UnmetCriteriaReport::current_hold(&row.history) {
            Ok(Some(_)) => true,
            Ok(None) => false,
            Err(error) => {
                tracing::warn!(
                    task_id,
                    %error,
                    "claim_stale kept visible: unmet-criteria hold unreadable",
                );
                false
            }
        }
    }
}

fn is_quiet_handed_off_diagnostics(diagnostics: &BTreeSet<&str>) -> bool {
    diagnostics.iter().all(|diagnostic| {
        matches!(
            *diagnostic,
            "reservation_expired" | "bound_run_terminal" | "bound_run_absent"
        )
    })
}

fn parse_claim_time(time: &str) -> Result<DateTime<Utc>, OrbitError> {
    DateTime::parse_from_rfc3339(time)
        .map(|time| time.with_timezone(&Utc))
        .map_err(|error| OrbitError::Store(format!("invalid claim timestamp: {error}")))
}

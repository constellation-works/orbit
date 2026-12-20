use orbit_common::OrbitError;
use orbit_store::contract::{ClaimEvidence, ClaimWorkerUpdate};
use orbit_types::task::{self, RecordedReviewSettlement, ReviewSettlementGate};
use orbit_types::workflow::{REVIEW_GATE_ARTIFACT, ReviewCertificate};
use serde_json::json;

use crate::app::review::gate::context::GateContext;
use crate::app::review::gate::judgement::{Delivery, verdict_comment, write_artifact};
use crate::app::task::TaskUpdateParams;
use crate::app::task::get_task;
use crate::app::task::get_task_artifact;
use crate::app::task::get_task_comments;
use crate::app::task::get_task_history;
use crate::app::task::update_task_as_system;
use crate::runtime::Run;

/// Give every task the certificate artifact and verdict comment, writing
/// only what is missing so a replay after a partial publish neither loses
/// nor duplicates evidence. A task already carrying a later attempt's
/// certificate keeps it.
pub(super) fn publish_certificate(
    runtime: &Run,
    context: &GateContext,
    certificate: &ReviewCertificate,
) -> Result<(), OrbitError> {
    let certificate_bytes = serde_json::to_vec_pretty(certificate)
        .map_err(|error| OrbitError::Execution(format!("serialize review certificate: {error}")))?;
    let landing = context
        .admission
        .as_ref()
        .is_some_and(|admission| admission.gates_landing());
    for task in &context.tasks {
        // [ORB-15130] A before-landing comment states the PR and the status
        // the store holds when it is written, not the before-PR template.
        let delivery = if landing {
            let current = get_task(runtime.stored(), &task.id)?;
            let merged =
                super::external_merge::merged_outside_orbit(runtime.host(), context, &current);
            Delivery::before_landing(&current, merged)
        } else {
            Delivery::BeforePr
        };
        let comment = verdict_comment(certificate, &delivery);
        let settlement = RecordedReviewSettlement::from_certificate(
            certificate,
            if landing {
                ReviewSettlementGate::BeforeLanding
            } else {
                ReviewSettlementGate::BeforePr
            },
        );
        let current = get_task_artifact(runtime.stored(), &task.id, REVIEW_GATE_ARTIFACT)?;
        let current_matches = current
            .as_ref()
            .is_some_and(|artifact| artifact.content == certificate_bytes);
        let superseded = current
            .as_ref()
            .and_then(|artifact| {
                serde_json::from_slice::<ReviewCertificate>(&artifact.content).ok()
            })
            .is_some_and(|held| {
                held.attempt_id != certificate.attempt_id && held.issued_at > certificate.issued_at
            });
        if superseded {
            continue;
        }
        if !current_matches {
            write_artifact(
                runtime,
                &task.id,
                &context.run_id,
                REVIEW_GATE_ARTIFACT,
                &certificate_bytes,
            )?;
        }
        // The status line may differ on a replay, so a comment already
        // posted for this attempt and verdict counts as disclosed.
        let disclosed = task::recorded_review_settlements(
            &get_task_history(runtime.stored(), &task.id)?,
            &get_task_comments(runtime.stored(), &task.id)?,
        )
        .iter()
        .any(|(_, held)| held.same_publication(&settlement));
        if !disclosed {
            post_comment(runtime, context, &task.id, &comment, &settlement)?;
        }
    }
    Ok(())
}

/// Post the verdict comment. A claimed leaf's comment crosses its binding to
/// the owner as claim evidence [ORB-13908].
fn post_comment(
    runtime: &Run,
    context: &GateContext,
    task_id: &str,
    comment: &str,
    settlement: &RecordedReviewSettlement,
) -> Result<(), OrbitError> {
    if context.claimed {
        runtime.route_worker_host_tool(
            "orbit.task.update",
            json!({
                "id": task_id,
                "_worker_update": ClaimWorkerUpdate {
                    evidence: ClaimEvidence {
                        comment: Some(comment.to_string()),
                        review_settlement: Some(settlement.clone()),
                        ..ClaimEvidence::default()
                    },
                    ..ClaimWorkerUpdate::default()
                },
            }),
        )?;
        return Ok(());
    }
    update_task_as_system(
        runtime,
        task_id,
        TaskUpdateParams {
            comment: Some(comment.to_string()),
            review_settlement: Some(settlement.clone()),
            ..TaskUpdateParams::default()
        },
        None,
    )?;
    Ok(())
}

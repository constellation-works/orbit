use orbit_store::contract::{
    ClaimCandidateRef, ClaimEvidence, ClaimFailure, ClaimMutation, LocalPullAdmission,
};
use orbit_types::task::HostOs;
use orbit_types::workflow::ClaimFailureClass;

use super::settlement::is_candidate_delivery_hold;
use crate::unit::distributed::{claim_failure_excludes_crew, claim_failure_suppresses_host};
use crate::unit::pull_drain::candidate::candidate_note;

/// The release comment's reason for a typed failure.
pub(super) fn release_reason(
    run: &orbit_types::workflow::JobRun,
    diagnostic: Option<(&str, &str)>,
    failure: &ClaimFailure,
) -> String {
    if is_candidate_delivery_hold(run, diagnostic) {
        return format!(
            "leaf {} held a candidate for operator inspection ({}){}",
            run.run_id,
            failure.reason,
            candidate_note(failure)
        );
    }
    let crew = failure.crew.as_deref().unwrap_or("its crew");
    if let Some(os) = failure.required_os() {
        return format!(
            "leaf {} stopped because a required check needs a {os} host, and this host runs {} \
             ({}); the owner decides whether the task can be limited to `{}` and requeued{}",
            run.run_id,
            HostOs::current().map_or("another OS", HostOs::as_str),
            failure.reason,
            os.tag(),
            candidate_note(failure)
        );
    }
    let mut why = match failure.class {
        ClaimFailureClass::Provider if failure.provider_limit => format!(
            "leaf {} ended on a `provider` failure: the provider of crew `{crew}` reported its \
             account's usage limit on this host ({}); the work was not attempted and the \
             release does not count against the task's release budget",
            run.run_id, failure.reason
        ),
        ClaimFailureClass::Provider if failure.provider_refusal => format!(
            "leaf {} ended on a `provider` failure: the provider of crew `{crew}` refused the \
             task's content ({}); the work was not judged, and the owner holds the task back \
             from that provider's crews",
            run.run_id, failure.reason
        ),
        ClaimFailureClass::Provider => format!(
            "leaf {} ended on a `provider` failure: it could not use the provider of crew \
             `{crew}` on this host ({}); the work was not attempted",
            run.run_id, failure.reason
        ),
        ClaimFailureClass::OperatorCancel => {
            format!("its leaf {} was cancelled ({})", run.run_id, failure.reason)
        }
        ClaimFailureClass::Transient if failure.owner_busy => format!(
            "leaf {} ended on a `transient` failure: the owner's store stayed locked past its \
             lock-wait deadline ({}); the work was not judged, the release does not count \
             against the task's release budget, and this drain backs its claims off briefly",
            run.run_id, failure.reason
        ),
        ClaimFailureClass::BaseConflict => format!(
            "leaf {} ended on a `base_conflict` failure: its committed candidate could not be \
             synchronized onto a base that moved under it ({})",
            run.run_id, failure.reason
        ),
        class => format!(
            "leaf {} ended on a `{}` failure that is not the candidate's ({})",
            run.run_id,
            class.as_str(),
            failure.reason
        ),
    };
    if claim_failure_suppresses_host(failure) {
        why.push_str(", and this drain claims no more work on this host in its window");
    } else if failure.provider_limit {
        why.push_str(", and this drain runs no more tasks on that provider's crews in its window");
    } else if claim_failure_excludes_crew(failure) {
        why.push_str(&format!(
            ", and this drain runs no more `{crew}` tasks in its window"
        ));
    }
    why.push_str(&candidate_note(failure));
    why
}

/// Hand an unfinished claim back to the owner: the task returns to the
/// backlog, and the comment names the drain that held it and why it gave it
/// back. Nothing is recorded as a failure — the work either never ran or was
/// stopped on purpose.
pub(crate) fn release_settlement(record: &LocalPullAdmission, why: &str) -> ClaimMutation {
    ClaimMutation::Release(release_evidence(record, why, false))
}

/// [`release_settlement`] for a launched leaf an operator stopped: typed
/// [`ClaimFailureClass::OperatorCancel`], so the owner returns the task to
/// backlog with the cancel reason and counts the release against its budget.
/// [ORB-15314] It keeps the leaf's committed `candidate`, as the leaf's own
/// cancel settlement would, so the task's next claim continues it.
pub(crate) fn operator_cancel_release(
    record: &LocalPullAdmission,
    why: &str,
    candidate: Option<ClaimCandidateRef>,
) -> ClaimMutation {
    let failure = ClaimFailure {
        class: ClaimFailureClass::OperatorCancel,
        review_decision_pending: false,
        reason: why.to_string(),
        crew: record
            .receipt
            .as_ref()
            .and_then(|receipt| receipt.task.as_ref())
            .and_then(|task| task.crew.clone()),
        candidate,
        provider_limit: false,
        provider_refusal: false,
        owner_busy: false,
        delivery_hold: false,
        os_requirement: None,
        upgrade_pending: false,
    };
    let mut evidence =
        release_evidence(record, &format!("{why}{}", candidate_note(&failure)), false);
    evidence.failure = Some(failure);
    ClaimMutation::Release(evidence)
}

pub(in crate::unit::pull_drain::drain) fn release_evidence(
    record: &LocalPullAdmission,
    why: &str,
    operator_hold: bool,
) -> ClaimEvidence {
    let disposition = if operator_hold {
        "The owner holds this task for an operator decision before another attempt."
    } else {
        "The task is back in the backlog and can be pulled again."
    };
    let drain = &record.request.run_context.run_id;
    let machine = &record.destination.execution_machine_id;
    ClaimEvidence {
        summary: Some(format!("released by follower drain {drain}: {why}")),
        comment: Some(format!(
            "Follower drain {drain} on {machine} released this claim: {why}. {disposition}"
        )),
        ..Default::default()
    }
}

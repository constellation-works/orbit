use orbit_common::text::floor_char_boundary;
use orbit_store::contract::{
    ClaimAttribution, ClaimMutation, ClaimedReviewCarry, LeafRootCause, LeafRunReport,
};
use orbit_types::workflow::{GIT_OBJECT_LINK_ESCAPE_ERROR_CODE, JobRunState};

use crate::app::run::run_error_step;

/// Largest failure excerpt a settlement carries. The whole diagnostic stays in
/// the executor's run record; the owner's reader needs enough to decide.
const MAX_FAILURE_EXCERPT_BYTES: usize = 8 * 1024;

/// Copy `carry` onto a failure or release that does not already name one.
/// Other mutations, and a carry with no ledgers, are unchanged. The first
/// recorded settlement is the one the owner receives, so both writers stamp
/// before that write.
pub(crate) fn attach_claimed_review(
    mut settlement: ClaimMutation,
    carry: Option<ClaimedReviewCarry>,
) -> ClaimMutation {
    let Some(carry) = carry.filter(|carry| !carry.ledgers.is_empty()) else {
        return settlement;
    };
    match &mut settlement {
        ClaimMutation::Fail(evidence) | ClaimMutation::Release(evidence)
            if evidence.claimed_review.is_none() =>
        {
            evidence.claimed_review = Some(carry);
        }
        _ => {}
    }
    settlement
}

/// The crew and model `run` resolved, as its settlement reports them.
pub(crate) fn leaf_attribution(run: &orbit_types::workflow::JobRun) -> ClaimAttribution {
    let named = |value: &Option<String>| value.clone().filter(|value| !value.trim().is_empty());
    ClaimAttribution {
        crew: named(&run.resolved_crew),
        crew_model: named(&run.crew_model),
        ..ClaimAttribution::default()
    }
}

/// The job, build and failing step `run`'s own record holds [ORB-20906]: its
/// recorded fields only, never the executing process's current build or text
/// read out of a diagnostic. A build or step the record never held is absent.
///
/// `diagnostic` is the terminalizing caller's typed `(code, message)`. That
/// caller settles inside its terminal write and records the matching job-level
/// step only afterwards, and only when the run holds no error yet. So it stands
/// in for that step here on the same condition: a recorded error always wins.
pub(crate) fn leaf_run_report(
    run: &orbit_types::workflow::JobRun,
    diagnostic: Option<(&str, &str)>,
) -> LeafRunReport {
    let has_cause = |cause: &LeafRootCause| cause.code.is_some() || cause.message.is_some();
    let git_hold = diagnostic.filter(|(code, _)| {
        run.state == JobRunState::Held && *code == GIT_OBJECT_LINK_ESCAPE_ERROR_CODE
    });
    let root_cause = git_hold
        .map(|(code, message)| {
            LeafRootCause {
                step: Some(run.job_id.to_string()),
                code: Some(code.to_string()),
                message: Some(message.to_string()),
            }
            .bounded()
        })
        .or_else(|| {
            run_error_step(run)
                .map(|step| LeafRootCause {
                    step: Some(step.target_id.to_string()),
                    code: step
                        .error_code
                        .clone()
                        .or_else(|| step.failure_code.as_ref().map(ToString::to_string)),
                    message: step.error_message.clone(),
                })
                .map(LeafRootCause::bounded)
                .filter(has_cause)
        })
        .or_else(|| {
            diagnostic.map(|(code, message)| {
                LeafRootCause {
                    step: Some(run.job_id.to_string()),
                    code: Some(code.to_string()),
                    message: Some(message.to_string()),
                }
                .bounded()
            })
        });
    LeafRunReport {
        run_id: run.run_id.to_string(),
        job_id: run.job_id.to_string(),
        build: run.build.clone(),
        root_cause,
    }
}

/// Copy the leaf `run`'s crew and model, and its run record's job, build and
/// failing step, onto a failure or release that does not already carry them.
/// Attribution and evidence only: the owner keeps them on the claim's
/// settlement record and in its separate evidence row. A typed handoff
/// carries no evidence, so its delivery reports crew and model beside it
/// instead. Like [`attach_claimed_review`], every writer stamps before the
/// first recorded settlement, which is the one the owner receives; that is
/// also what keeps the evidence the leaf's own, taken before any later
/// executable can resend it.
pub(crate) fn attach_leaf_attribution(
    mut settlement: ClaimMutation,
    run: Option<&orbit_types::workflow::JobRun>,
    diagnostic: Option<(&str, &str)>,
) -> ClaimMutation {
    let Some(run) = run else {
        return settlement;
    };
    let attribution = leaf_attribution(run);
    match &mut settlement {
        ClaimMutation::Fail(evidence) | ClaimMutation::Release(evidence) => {
            if evidence.crew.is_none() && evidence.crew_model.is_none() {
                evidence.crew = attribution.crew;
                evidence.crew_model = attribution.crew_model;
            }
            if evidence.leaf_run.is_none() {
                evidence.leaf_run = Some(leaf_run_report(run, diagnostic));
            }
        }
        _ => {}
    }
    settlement
}

pub(super) fn terminal_failure_summary_with(
    run: &orbit_types::workflow::JobRun,
    diagnostic: Option<(&str, &str)>,
) -> String {
    let mut summary = format!(
        "Outcome: failed\nClaimed leaf {} terminated as {} without an acknowledged typed handoff.",
        run.run_id, run.state
    );
    let failed_step = run
        .steps
        .iter()
        .rev()
        .find(|step| step.error_code.is_some() || step.error_message.is_some());
    if let Some(step) = failed_step {
        summary.push_str(&format!("\nFailed step: {}", step.target_id));
        if let Some(code) = step.error_code.as_deref() {
            summary.push_str(&format!(" ({code})"));
        }
        if let Some(message) = step
            .error_message
            .as_deref()
            .map(str::trim)
            .filter(|message| !message.is_empty())
        {
            let cut = floor_char_boundary(message, MAX_FAILURE_EXCERPT_BYTES);
            summary.push_str("\nError: ");
            summary.push_str(&message[..cut]);
            if cut < message.len() {
                summary.push_str(&format!(" [truncated to {cut} of {} bytes]", message.len()));
            }
        }
    } else if let Some((code, message)) = diagnostic {
        summary.push_str(&format!(
            "\nTerminal diagnostic ({code}): {}",
            message.trim()
        ));
    }
    summary.push_str(&format!(
        "\nInspect the run on its execution host: `orbit run show {}`.",
        run.run_id
    ));
    summary
}

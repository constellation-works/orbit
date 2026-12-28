//! Pull-drain health: protocol skew on the latest pull, validation gates that
//! drifted from the owner's, and follower settlements not yet delivered.

use crate::app::doctor::*;
use crate::app::run::JobRunListParams;
use crate::app::run::PULL_DRAIN_JOB;
use crate::app::run::list_job_runs_observed;
use crate::app::run::read_run_state;
use crate::runtime::Host;
use crate::runtime::Stored;
use crate::unit::distributed::PendingPullSettlements;
use crate::unit::distributed::pull_gate_drift;
use crate::unit::pull_drain::pending_pull_settlements;

/// The settle-only pass that delivers waiting pull settlements.
const SETTLE_COMMAND: &str = "orbit run auto --stop";

/// A workspace whose job definitions are not installed yet has run no pull
/// drain. The report observes it without installing them, so it names the
/// setup step instead of failing the probe.
fn pull_job_not_installed(check_name: &str, error: &OrbitError) -> Option<WorkspaceDoctorResult> {
    matches!(
        error,
        OrbitError::NotFound {
            kind: crate::NotFoundKind::Job,
            ..
        }
    )
    .then(|| {
        actionable_check(
            check_name,
            WorkspaceDoctorStatus::Skipped,
            "the pull drain job is not installed in this workspace, so no pull drain has run"
                .to_string(),
            "Run `orbit init` to install the workspace's job definitions; `orbit doctor` only observes them."
                .to_string(),
        )
    })
}

/// The latest pull window remains actionable after it ends on wire skew.
/// A newer healthy window supersedes that diagnosis, avoiding stale warnings.
pub(in crate::app::doctor) fn doctor_check_pull_protocol(runtime: &Host) -> WorkspaceDoctorResult {
    const CHECK: &str = "pull-protocol";
    let inspect = || -> Result<Option<String>, OrbitError> {
        // [ORB-25811] Observed, not reconciled: a reconciling list finalizes a
        // stale pull drain and releases its reservations on any runtime that is
        // not write-free, including a same-generation read-only one.
        let runs = list_job_runs_observed(
            runtime,
            JobRunListParams {
                job_id: Some(PULL_DRAIN_JOB.to_string()),
                limit: Some(1),
                ..Default::default()
            },
        )?;
        let Some(run) = runs.first() else {
            return Ok(None);
        };
        let state = read_run_state(runtime.stored(), &run.run_id)?;
        let pass = state
            .as_ref()
            .and_then(|state| state.pull_drain.drain_last_pass.as_ref());
        let failure = run
            .steps
            .iter()
            .find(|step| step.error_code.as_deref() == Some("protocol_skew"));
        if failure.is_some()
            || pass
                .is_some_and(|pass| pass.last_pass_error_code.as_deref() == Some("protocol_skew"))
        {
            let detail = failure
                .and_then(|step| step.error_message.as_deref())
                .or_else(|| pass.and_then(|pass| pass.last_pass_error.as_deref()))
                .unwrap_or("pull request schema mismatch");
            return Ok(Some(format!(
                "{} ended {} with protocol_skew: {detail}",
                run.run_id, run.state
            )));
        }
        Ok(None)
    };
    match inspect() {
        Ok(Some(message)) => actionable_check(CHECK, WorkspaceDoctorStatus::Warning, message,
            "Deploy matching Orbit builds on the owner and follower, restart their long-lived processes, then start a new pull drain.".to_string()),
        Ok(None) => check(CHECK, WorkspaceDoctorStatus::Ok, "no protocol skew recorded on the latest pull drain".to_string()),
        Err(error) => pull_job_not_installed(CHECK, &error).unwrap_or_else(|| check(CHECK, WorkspaceDoctorStatus::Warning, format!("cannot inspect pull protocol: {error}"))),
    }
}

/// [ORB-15622] Whether this replica's `workflow.required_validation_commands`,
/// `review.baseline_commands` and `pr.required_fields` differ from the
/// owner's, as the latest pull drain recorded the owner's from its probe at
/// submission. Claimed leaves validate against the owner's validation gates
/// each claim captures (a leaf of an older owner falls back to this copy), but
/// they read `pr.required_fields` from this copy, and untracked config drifts
/// silently.
pub(in crate::app::doctor) fn doctor_check_pull_gates(runtime: &Host) -> WorkspaceDoctorResult {
    const CHECK: &str = "pull-gates";
    let inspect = || -> Result<Option<Option<String>>, OrbitError> {
        // [ORB-25811] Observed, not reconciled; see `doctor_check_pull_protocol`.
        let runs = list_job_runs_observed(
            runtime,
            JobRunListParams {
                job_id: Some(PULL_DRAIN_JOB.to_string()),
                limit: Some(1),
                ..Default::default()
            },
        )?;
        let Some(run) = runs.first() else {
            return Ok(None);
        };
        pull_gate_drift(runtime.stored(), &run.run_id).map(Some)
    };
    match inspect() {
        Ok(None) => check(
            CHECK,
            WorkspaceDoctorStatus::Skipped,
            "no pull drain has run from this checkout".to_string(),
        ),
        Ok(Some(None)) => check(
            CHECK,
            WorkspaceDoctorStatus::Ok,
            "validation gates match the owner's as the latest pull drain recorded them".to_string(),
        ),
        Ok(Some(Some(drift))) => actionable_check(
            CHECK,
            WorkspaceDoctorStatus::Warning,
            drift,
            "Copy the owner's `workflow.required_validation_commands`, \
             `review.baseline_commands` and `pr.required_fields` into this replica's \
             `.orbit/config.toml`, then start a new pull drain. In the owner's checkout of \
             the workspace, `orbit config get workflow.required_validation_commands`, \
             `orbit config get review.baseline_commands` and \
             `orbit config get pr.required_fields` print them."
                .to_string(),
        ),
        Err(error) => pull_job_not_installed(CHECK, &error).unwrap_or_else(|| {
            check(
                CHECK,
                WorkspaceDoctorStatus::Warning,
                format!("cannot inspect pull validation gates: {error}"),
            )
        }),
    }
}

/// Follower pull settlements recorded locally but never delivered to the
/// owner. Nothing retries delivery on a timer, so the owner keeps the claim
/// `running` until an operator runs a settle-only pass; this row is what makes
/// that wait visible. A workspace that never pulled reports none.
pub(in crate::app::doctor) fn doctor_check_pull_settlements(
    runtime: &Stored,
) -> WorkspaceDoctorResult {
    let row = pull_settlements_finding(pending_pull_settlements(runtime), chrono::Utc::now());
    let names_stop = row
        .remediation
        .as_deref()
        .is_some_and(|text| text.contains(&format!("`{SETTLE_COMMAND}`")));
    match runtime.base().workspace_id() {
        Ok(workspace) if names_stop => row.with_call(RemediationCall {
            command: SETTLE_COMMAND.to_string(),
            tool: "orbit.workflow".to_string(),
            input: serde_json::json!({ "action": "auto", "mode": "stop", "workspace": workspace }),
        }),
        _ => row,
    }
}

fn pull_settlements_finding(
    pending: Result<PendingPullSettlements, OrbitError>,
    now: chrono::DateTime<chrono::Utc>,
) -> WorkspaceDoctorResult {
    const CHECK: &str = "pull-settlements";
    let pending = match pending {
        Ok(pending) => pending,
        Err(error) => {
            return check(
                CHECK,
                WorkspaceDoctorStatus::Warning,
                format!("cannot inspect pull settlements: {error}"),
            );
        }
    };
    if pending.count == 0 {
        return check(
            CHECK,
            WorkspaceDoctorStatus::Ok,
            "no pull settlements are waiting to be delivered to an owner".to_string(),
        );
    }
    let oldest = pending
        .oldest_age(now)
        .map(|age| format!(", the oldest waiting {}", format_age(age)))
        .unwrap_or_default();
    actionable_check(
        CHECK,
        WorkspaceDoctorStatus::Warning,
        format!(
            "{} pull settlement(s) recorded here but not delivered to the owner{oldest}; the \
             owner still shows those claims as running and nothing retries on a timer",
            pending.count
        ),
        format!(
            "Run `{SETTLE_COMMAND}` once the owner is reachable to deliver them, then rerun \
             `orbit doctor`."
        ),
    )
}

/// Coarse age for a diagnostic line: the two most significant units.
pub(in crate::app::doctor) fn format_age(age: chrono::Duration) -> String {
    let seconds = age.num_seconds().max(0);
    let (days, hours, minutes) = (
        seconds / 86_400,
        seconds % 86_400 / 3_600,
        seconds % 3_600 / 60,
    );
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        format!("{seconds}s")
    }
}

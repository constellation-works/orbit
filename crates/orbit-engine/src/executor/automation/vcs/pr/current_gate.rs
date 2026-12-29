//! The `ci.current_gates` answer, parsed once.
//!
//! The provider adapter reports the effective branch-policy gates for one
//! head, the check runs and statuses it reported, and the workflow evidence
//! around them as JSON. Readers take [`CurrentGatesAnswer`] and never index
//! that response by provider field name. Unknown fields are ignored.

use orbit_common::OrbitError;
use orbit_types::workflow::{PrInfrastructureEvidence, RequiredGate};
use serde_json::Value;

use super::ReadView;
use super::answer::{CheckState, classify_check_fields};

/// Why the policy part of a current-gates answer cannot be read.
#[derive(Debug, thiserror::Error)]
pub(in crate::executor::automation::vcs) enum CurrentGatesError {
    /// The private operation itself failed.
    #[error("{0}")]
    Read(#[from] OrbitError),
    /// No completion wait budget remains for the required-check policy read.
    #[error("no completion wait budget remains for required-check policy")]
    NoWaitBudget,
    /// The pull request did not report the head and base the read needs.
    #[error("the pull request did not report its head and base")]
    NoHeadAndBase,
    /// The answer carried no `missing` list.
    #[error("the current-gates answer named no missing checks")]
    NoMissingList,
    /// A `missing` entry carried no check name.
    #[error("the current-gates answer named an unreadable check")]
    UnreadableCheck,
    /// `failed_workflow_runs` did not match the evidence contract.
    #[error("unreadable failed workflow evidence: {0}")]
    FailedWorkflowEvidence(serde_json::Error),
}

/// One `ci.current_gates` response.
#[derive(Debug)]
pub(in crate::executor::automation::vcs) struct CurrentGatesAnswer {
    /// Whether every policy-required gate has succeeded on the head. Only an
    /// explicit `true` counts.
    gates_passed: bool,
    policy: Result<PolicyGates, CurrentGatesError>,
}

impl CurrentGatesAnswer {
    /// Parse a `ci.current_gates` response. The pass flag is always readable;
    /// the policy detail is read on demand through [`Self::into_policy`].
    pub(in crate::executor::automation::vcs) fn from_response(response: &Value) -> Self {
        Self {
            gates_passed: response.get("gates_passed") == Some(&Value::Bool(true)),
            policy: PolicyGates::parse(response),
        }
    }

    /// Whether every policy-required gate has succeeded on the head.
    pub(in crate::executor::automation::vcs) fn gates_passed(&self) -> bool {
        self.gates_passed
    }

    /// The policy detail, or why it is unreadable.
    pub(in crate::executor::automation::vcs) fn into_policy(
        self,
    ) -> Result<PolicyGates, CurrentGatesError> {
        self.policy
    }
}

/// What current branch policy still owes on the observed head.
#[derive(Debug)]
pub(in crate::executor::automation::vcs) struct PolicyGates {
    pub(in crate::executor::automation::vcs) failed_workflow_runs: Vec<PrInfrastructureEvidence>,
    /// Policy-required checks named by the base branch's effective rules and
    /// classic branch protection.
    pub(in crate::executor::automation::vcs) required: Vec<RequiredGate>,
    /// Policy-required checks the head has not reported at all.
    pub(in crate::executor::automation::vcs) missing: Vec<String>,
    /// Policy-required checks the head reported still running, with no
    /// failed report. The required-checks GraphQL read can settle before
    /// such a check is reported as required (or name it differently), while
    /// branch policy and the check-runs read already agree it is required
    /// and running [ORB-21458]: that is a wait, not an unsatisfied refusal.
    pub(in crate::executor::automation::vcs) pending: Vec<String>,
    /// Policy-required checks the head reported failed. A failed gate
    /// keeps its existing recovery or stop, never a merge-state wait.
    pub(in crate::executor::automation::vcs) failed: Vec<String>,
    /// Policy requires at least one check, and the head reported none of
    /// them in any state [ORB-23812].
    pub(in crate::executor::automation::vcs) every_required_missing: bool,
    /// The forge adapter reported a workflow run for this head [ORB-24457].
    pub(in crate::executor::automation::vcs) head_workflow_present: bool,
}

impl PolicyGates {
    fn parse(gates: &Value) -> Result<Self, CurrentGatesError> {
        let missing: Vec<String> = gates
            .get("missing")
            .and_then(Value::as_array)
            .ok_or(CurrentGatesError::NoMissingList)?
            .iter()
            .map(|gate| {
                gate.get("context")
                    .and_then(Value::as_str)
                    .filter(|context| !context.is_empty())
                    .map(ToOwned::to_owned)
                    .ok_or(CurrentGatesError::UnreadableCheck)
            })
            .collect::<Result<_, _>>()?;
        let required = required_gates(gates);
        let (pending, failed) = pending_and_failed(gates, &required, &missing);
        let every_required_missing =
            !required.is_empty() && required.iter().all(|gate| missing.contains(&gate.context));
        // A missing field is "no run": scripted hosts that omit it keep the
        // dropped-event path. The engine does not read provider status strings.
        let head_workflow_present = gates
            .pointer("/head_workflow_run/present")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let failed_workflow_runs = gates
            .get("failed_workflow_runs")
            .map(|value| {
                serde_json::from_value(value.clone())
                    .map_err(CurrentGatesError::FailedWorkflowEvidence)
            })
            .transpose()?
            .unwrap_or_default();
        Ok(Self {
            failed_workflow_runs,
            required,
            missing,
            pending,
            failed,
            every_required_missing,
            head_workflow_present,
        })
    }
}

struct GateCheckRun {
    name: Option<String>,
    app_id: Option<u64>,
    state: Option<CheckState>,
}

struct GateStatus {
    context: Option<String>,
    state: Option<CheckState>,
}

/// Run `ci.current_gates` with `input` and parse its answer.
pub(in crate::executor::automation::vcs) fn read_current_gates(
    view: &ReadView<'_>,
    input: Value,
) -> Result<CurrentGatesAnswer, OrbitError> {
    let response = view.current_gates(input)?;
    Ok(CurrentGatesAnswer::from_response(&response))
}

fn required_gates(gates: &Value) -> Vec<RequiredGate> {
    gates
        .get("required")
        .and_then(Value::as_array)
        .map(|required| {
            required
                .iter()
                .filter_map(|gate| {
                    let context = gate.get("context").and_then(Value::as_str)?;
                    (!context.is_empty()).then(|| RequiredGate {
                        context: context.to_string(),
                        app_id: gate.get("app_id").and_then(Value::as_u64),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The check runs the head reported. The answer carries the provider's list
/// object under `checks.check_runs`; a bare list is read the same way.
fn reported_check_runs(gates: &Value) -> Option<Vec<GateCheckRun>> {
    let checks = gates.get("checks")?;
    let list = checks
        .as_array()
        .or_else(|| checks.get("check_runs").and_then(Value::as_array))?;
    Some(
        list.iter()
            .map(|check| GateCheckRun {
                name: check
                    .get("name")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                app_id: check.pointer("/app/id").and_then(Value::as_u64),
                state: classify_check_fields(
                    None,
                    check.get("status").and_then(Value::as_str),
                    check.get("conclusion").and_then(Value::as_str),
                ),
            })
            .collect(),
    )
}

/// The statuses the head reported, under `statuses.statuses` or as a bare list.
fn reported_statuses(gates: &Value) -> Option<Vec<GateStatus>> {
    let statuses = gates.get("statuses")?;
    let list = statuses
        .as_array()
        .or_else(|| statuses.get("statuses").and_then(Value::as_array))?;
    Some(
        list.iter()
            .map(|status| GateStatus {
                context: status
                    .get("context")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned),
                state: classify_check_fields(
                    status.get("state").and_then(Value::as_str),
                    None,
                    None,
                ),
            })
            .collect(),
    )
}

/// Policy-required gates the head reported still running, and those it
/// reported failed. A gate that also reported a failure is failed, never
/// pending: a failed gate keeps its existing recovery or stop, never a wait.
/// A check state this reader does not recognize is neither.
fn pending_and_failed(
    gates: &Value,
    required: &[RequiredGate],
    missing: &[String],
) -> (Vec<String>, Vec<String>) {
    let Some(checks) = reported_check_runs(gates) else {
        return (Vec::new(), Vec::new());
    };
    if gates.get("required").and_then(Value::as_array).is_none() {
        return (Vec::new(), Vec::new());
    }
    let statuses = reported_statuses(gates);
    let mut pending: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    for gate in required {
        let context = gate.context.as_str();
        if missing.iter().any(|name| name == context)
            || pending.iter().any(|name| name == context)
            || failed.iter().any(|name| name == context)
        {
            continue;
        }
        let mut present = false;
        let mut running = false;
        let mut gate_failed = false;
        let mut note = |state: Option<CheckState>| {
            present = true;
            match state {
                Some(CheckState::Pending) => running = true,
                Some(CheckState::Failed) => gate_failed = true,
                Some(CheckState::Passed) | None => {}
            }
        };
        for check in &checks {
            if check.name.as_deref() == Some(context)
                && gate.app_id.is_none_or(|app| check.app_id == Some(app))
            {
                note(check.state);
            }
        }
        if gate.app_id.is_none()
            && let Some(statuses) = &statuses
        {
            for status in statuses {
                if status.context.as_deref() == Some(context) {
                    note(status.state);
                }
            }
        }
        if present && gate_failed {
            failed.push(context.to_string());
        } else if present && running {
            pending.push(context.to_string());
        }
    }
    (pending, failed)
}

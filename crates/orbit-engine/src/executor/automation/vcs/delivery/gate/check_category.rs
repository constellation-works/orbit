//! Categorizing pull-request status checks into required, review-owed and
//! optional checks from the latest gate observation.

use orbit_types::workflow::RequiredGate;
use serde_json::{Value, json};

use crate::executor::automation::vcs::pr::answer::{
    CheckState, PullRequestStatus, RequiredChecks, StatusCheck,
};
use crate::executor::automation::vcs::pr::diagnostics;

/// How the latest `checked_pr_state` observation classified the head's checks
/// against branch policy.
#[derive(Clone, Debug, Default)]
pub(super) enum ObservedCheckPolicy {
    #[default]
    NotCollected,
    /// Branch protection, rulesets and/or forge `isRequired` flags identified
    /// specific required checks; every other non-owed check on the head is
    /// optional.
    BranchRules {
        required_checks: RequiredChecks,
        configured: Vec<RequiredGate>,
    },
    /// The base branch required no status checks (both `isRequired` and policy
    /// rules were empty), so every reported check on the head is required for
    /// this landing.
    AllReportedWithoutBranchRule { required_checks: RequiredChecks },
}

impl ObservedCheckPolicy {
    /// Whether `check` is explicitly owed by the before-landing review.
    pub(super) fn is_review_owed(check: &StatusCheck, owed: &[String]) -> bool {
        owed.iter().any(|name| check.matches_name(name))
    }

    /// Whether this observation established explicit branch-policy required
    /// checks (so other non-owed checks on the head are optional).
    pub(super) fn has_branch_rules(&self) -> bool {
        matches!(self, Self::BranchRules { .. })
    }

    /// Whether `check` is required under this observation's policy. When
    /// policy was not collected or the base requires no status checks, every
    /// reported check stays required (fail-closed).
    pub(super) fn is_required(&self, check: &StatusCheck) -> bool {
        match self {
            Self::NotCollected | Self::AllReportedWithoutBranchRule { .. } => true,
            Self::BranchRules {
                required_checks,
                configured,
            } => {
                if required_checks
                    .checks
                    .iter()
                    .any(|required| answers_required(check, required))
                {
                    return true;
                }
                configured.iter().any(|gate| {
                    check.proves(gate)
                        || (gate.app_id.is_some()
                            && check.app_id.is_none()
                            && required_checks
                                .contexts
                                .iter()
                                .any(|ctx| ctx.proves(gate) && same_rollup_entry(ctx, check)))
                })
            }
        }
    }

    /// Failed checks that actually gate owner landing: policy-required and
    /// review-owed failures only. When branch policy was not collected or the
    /// base requires no status checks, every failed check stays gating.
    pub(super) fn gating_failed_checks(
        &self,
        status: &PullRequestStatus,
        owed: &[String],
    ) -> Vec<(Option<String>, String)> {
        let mut failed: Vec<(Option<String>, String)> = Vec::new();
        let mut push_unique = |workflow: Option<String>, name: String| {
            let duplicate = failed.iter().any(|(existing_workflow, existing_name)| {
                existing_name == &name
                    && (existing_workflow.is_none()
                        || workflow.is_none()
                        || existing_workflow == &workflow)
            });
            if !duplicate {
                failed.push((workflow, name));
            }
        };
        for check in status.status_checks.iter().flatten() {
            let is_failed = check.state == Some(CheckState::Failed)
                || check.owed_state == Some(CheckState::Failed);
            if !is_failed {
                continue;
            }
            if !(Self::is_review_owed(check, owed) || self.is_required(check)) {
                continue;
            }
            if let Some(name) = &check.name {
                push_unique(check.workflow_name.clone(), name.clone());
            }
        }
        // The required-checks read is newer than `pr.status`. Include required
        // failures that concluded between those reads so none is dropped.
        match self {
            Self::NotCollected => {}
            Self::AllReportedWithoutBranchRule { required_checks } => {
                for check in required_checks
                    .checks
                    .iter()
                    .filter(|check| check.state == Some(CheckState::Failed))
                {
                    if let Some(name) = &check.name {
                        push_unique(check.workflow_name.clone(), name.clone());
                    }
                }
            }
            Self::BranchRules {
                required_checks,
                configured,
            } => {
                for check in required_checks
                    .checks
                    .iter()
                    .filter(|check| check.state == Some(CheckState::Failed))
                {
                    if let Some(name) = &check.name {
                        push_unique(check.workflow_name.clone(), name.clone());
                    }
                }
                for ctx in required_checks.contexts.iter().filter(|ctx| {
                    ctx.state == Some(CheckState::Failed)
                        && configured.iter().any(|gate| ctx.proves(gate))
                }) {
                    if let Some(name) = &ctx.name {
                        push_unique(ctx.workflow_name.clone(), name.clone());
                    }
                }
            }
        }
        failed
    }

    /// Display names of failed optional checks (neither required nor
    /// review-owed) under explicit branch rules. Empty when policy was not
    /// collected or the base requires no status checks.
    pub(super) fn optional_failed_names(
        &self,
        status: &PullRequestStatus,
        owed: &[String],
    ) -> Vec<String> {
        let Self::BranchRules {
            required_checks, ..
        } = self
        else {
            return Vec::new();
        };
        let mut names = Vec::new();
        for check in status.status_checks.iter().flatten() {
            if check.state == Some(CheckState::Failed)
                && !Self::is_review_owed(check, owed)
                && !self.is_required(check)
            {
                names.push(check.display_name());
            }
        }
        for ctx in &required_checks.contexts {
            if ctx.state == Some(CheckState::Failed)
                && !Self::is_review_owed(ctx, owed)
                && !self.is_required(ctx)
            {
                names.push(ctx.display_name());
            }
        }
        names.sort();
        names.dedup();
        names
    }

    /// Bounded, redacted landing-record projection distinguishing required,
    /// review-owed and optional checks observed on the current head. A check
    /// both reads report is recorded as the newer one saw it: the
    /// required-checks read, unless `required_read_reused` says that an
    /// earlier poll's answer stood in for it.
    pub(super) fn diagnostic(
        &self,
        status: &PullRequestStatus,
        owed: &[String],
        required_read_reused: bool,
    ) -> Value {
        let (policy_label, required_checks, configured) = match self {
            Self::NotCollected => return json!({"state": "not_collected"}),
            Self::BranchRules {
                required_checks,
                configured,
            } => ("branch_rules", required_checks, configured.as_slice()),
            Self::AllReportedWithoutBranchRule { required_checks } => (
                "all_reported_without_branch_rule",
                required_checks,
                [].as_slice(),
            ),
        };
        let reported: Vec<&StatusCheck> = status.status_checks.iter().flatten().collect();
        let mut required_read: Vec<&StatusCheck> = required_checks.contexts.iter().collect();
        add_unseen(&mut required_read, required_checks.checks.iter());
        let (mut observed, older) = if required_read_reused {
            (reported, required_read)
        } else {
            (required_read, reported)
        };
        add_unseen(&mut observed, older.into_iter());
        let mut required_entries = Vec::new();
        let mut review_owed_entries = Vec::new();
        let mut optional_entries = Vec::new();
        for check in &observed {
            let req = self.is_required(check);
            let rev_owed = Self::is_review_owed(check, owed);
            if req {
                required_entries.push(diagnostics::check_category_entry(check));
            }
            if rev_owed {
                review_owed_entries.push(diagnostics::check_category_entry(check));
            }
            if !req && !rev_owed {
                optional_entries.push(diagnostics::check_category_entry(check));
            }
        }
        for gate in configured {
            let reported = observed.iter().any(|check| {
                check.proves(gate)
                    || (gate.app_id.is_some()
                        && check.app_id.is_none()
                        && required_checks
                            .contexts
                            .iter()
                            .any(|ctx| ctx.proves(gate) && same_rollup_entry(ctx, check)))
            });
            if !reported {
                required_entries.push(missing_check_entry(&gate.context, gate.app_id));
            }
        }
        for owed_name in owed {
            if !observed.iter().any(|check| check.matches_name(owed_name)) {
                review_owed_entries.push(missing_check_entry(owed_name, None));
            }
        }
        json!({
            "state": "collected",
            "policy": policy_label,
            "required": diagnostics::collection(&required_entries, Clone::clone),
            "review_owed": diagnostics::collection(&review_owed_entries, Clone::clone),
            "optional": diagnostics::collection(&optional_entries, Clone::clone),
        })
    }
}

fn missing_check_entry(name: &str, app_id: Option<u64>) -> Value {
    json!({
        "name": diagnostics::category_text(name),
        "workflow": {"state": "missing"},
        "app_id": app_id,
        "state": "missing",
        "owed_state": "missing",
    })
}

/// Appends the `older` entries `observed` has no reading of.
fn add_unseen<'a>(
    observed: &mut Vec<&'a StatusCheck>,
    older: impl Iterator<Item = &'a StatusCheck>,
) {
    let newer = observed.len();
    for check in older {
        if !observed[..newer]
            .iter()
            .any(|item| same_rollup_entry(item, check))
        {
            observed.push(check);
        }
    }
}

/// Whether `check` is the check the forge marked `required`. The forge answers
/// per check, so another known app's check of the same name is not it. A check
/// without a workflow or an app matches on what is known.
fn answers_required(check: &StatusCheck, required: &StatusCheck) -> bool {
    check.name.is_some()
        && check.name == required.name
        && apps_agree(check, required)
        && (check.workflow_name.is_none() || check.workflow_name == required.workflow_name)
}

/// Two apps may report under one name, so known app identities have to agree.
fn apps_agree(left: &StatusCheck, right: &StatusCheck) -> bool {
    left.app_id.is_none() || right.app_id.is_none() || left.app_id == right.app_id
}

/// The same check in two reads.
fn same_rollup_entry(left: &StatusCheck, right: &StatusCheck) -> bool {
    left.name.is_some()
        && left.name == right.name
        && apps_agree(left, right)
        && (left.workflow_name.is_none()
            || right.workflow_name.is_none()
            || left.workflow_name == right.workflow_name)
}

//! The base a merge lands on, confirmed unchanged since its evidence was read.
//!
//! A landing verdict judges the head's checks against the required-check
//! policy of one base, at one tip. The base can be retargeted, advanced or
//! given another policy between that read and the merge request, and
//! GitHub's merge conditions only the head sha. Immediately before the merge
//! request, the base name, its tip and its policy are read again; any change,
//! or any of them unread, refuses the merge.

use orbit_common::OrbitError;
use orbit_types::workflow::DeliveryRefusal;
use serde_json::{Value, json};
use std::path::Path;

use crate::context::HostEnvironment;
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::pr_answers::answer::RequiredChecks;

/// The base branch, its tip and its required-check policy, as one mergeable
/// verdict read them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) struct MergeBaseEvidence {
    base: String,
    tip: Option<String>,
    policy: Value,
}

impl MergeBaseEvidence {
    pub(super) fn new(base: &str, tip: Option<&str>, document: &Value) -> Self {
        Self {
            base: base.to_string(),
            tip: tip.map(ToOwned::to_owned),
            policy: policy_of(document),
        }
    }
}

/// The two policy sources of a `pr.required_checks` policy answer.
fn policy_of(document: &Value) -> Value {
    json!({
        "effective_rules": document.get("effective_rules"),
        "classic_protection": document.get("classic_protection"),
    })
}

/// Read the pull request's base, its tip and its policy again, and refuse
/// unless all three match `evidence`. A missing verdict, an unreported tip
/// or a failed read refuses: none can show the base is unchanged.
pub(in crate::executor::automation::vcs) fn confirm_merge_base<H: HostEnvironment + ?Sized>(
    host: &H,
    workspace: &Path,
    pr: &str,
    evidence: Option<&MergeBaseEvidence>,
    deadline_ms: Option<u64>,
) -> Result<(), OrbitError> {
    let refuse = |why: String| OrbitError::DeliveryRefused {
        cause: None,
        refusal: DeliveryRefusal::EvidenceStale,
        message: format!(
            "delivery_evidence_stale: pull request #{pr} {why}; no merge was sent, so the task \
             stays in review"
        ),
    };
    let Some(evidence) = evidence else {
        return Err(refuse(
            "has no base and policy evidence from its landing verdict".into(),
        ));
    };
    let Some(tip) = evidence.tip.as_deref() else {
        return Err(refuse(format!(
            "did not report the tip of base '{}' with its landing evidence",
            evidence.base
        )));
    };
    let mut input = json!({"pr": pr, "workspace_path": workspace.to_string_lossy()});
    if let Some(deadline_ms) = deadline_ms {
        input["deadline_ms"] = json!(deadline_ms);
    }
    let current = host
        .run_private_vcs_operation(operations::PR_REQUIRED_CHECKS, input.clone())
        .and_then(|answer| RequiredChecks::from_response(&answer))
        .map_err(|error| refuse(format!("base could not be read again ({error})")))?;
    let base = current.reported_base.as_deref().unwrap_or("<none>");
    if base != evidence.base {
        return Err(refuse(format!(
            "now targets base '{base}', not '{}' as its landing evidence read",
            evidence.base
        )));
    }
    let now = current.base_sha.as_deref().unwrap_or("<none>");
    if now != tip {
        return Err(refuse(format!(
            "base '{base}' moved from {tip} to {now} after its landing evidence was read"
        )));
    }
    input["policy_rest_only"] = json!(true);
    input["base_branch"] = json!(evidence.base);
    input[operations::FINAL_PASS_FIELD] = json!(true);
    let policy = host
        .run_private_vcs_operation(operations::PR_REQUIRED_CHECKS, input)
        .map_err(|error| refuse(format!("base policy could not be read again ({error})")))?;
    if policy_of(&policy) != evidence.policy {
        return Err(refuse(format!(
            "base '{base}' changed its required-check policy after its landing evidence was read"
        )));
    }
    Ok(())
}

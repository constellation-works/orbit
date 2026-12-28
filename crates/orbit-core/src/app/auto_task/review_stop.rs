//! The operator's say over Orbit's own reviews: only an operator switches off
//! a shipped review automation or waives a failed delivery batch.
//!
//! A shipped review is a default whose bundled body tags the tasks it mints as
//! a code or security review. The bundled body decides, never the workspace's
//! copy, so editing the local definition does not take it out of the rule.

use orbit_common::OrbitError;
use orbit_common::governance::authorization::AUTO_TASK_STOP_REVIEW_OPERATION_ID;
use orbit_common::process::shell::quote_posix_arg_if_needed;
use orbit_common::protocol::yaml::parse_auto_task_yaml;
use std::collections::BTreeSet;
use std::sync::OnceLock;

use super::DEFAULT_AUTO_TASK_FILES;
use crate::app::task::TaskAutoTaskPort;
use crate::app::tool_call::Caller;
use crate::runtime::Run;

/// Tag endings that mark a minted task as a review of the workspace's code:
/// `code-review`, `delivery-code-review`, `security-review` and the like.
const REVIEW_TAG_ENDINGS: [&str; 2] = ["code-review", "security-review"];

/// Binds `task`'s [`TaskAutoTaskPort`]. The answer needs no runtime: it is a
/// fact of the binary.
pub(crate) struct TaskPort;

impl TaskAutoTaskPort for TaskPort {
    fn is_shipped_review(&self, name: &str) -> bool {
        is_shipped_review(name)
    }
}

/// Whether `name` is a review automation Orbit ships. A bundled body that does
/// not parse counts as a review, so the rule fails closed.
fn is_shipped_review(name: &str) -> bool {
    static REVIEWS: OnceLock<BTreeSet<&'static str>> = OnceLock::new();
    REVIEWS
        .get_or_init(|| {
            DEFAULT_AUTO_TASK_FILES
                .iter()
                .filter(|(_, body)| {
                    parse_auto_task_yaml(body).map_or(true, |definition| {
                        definition
                            .template
                            .tags
                            .iter()
                            .any(|tag| is_review_tag(tag))
                    })
                })
                .map(|(name, _)| *name)
                .collect()
        })
        .contains(name)
}

fn is_review_tag(tag: &str) -> bool {
    REVIEW_TAG_ENDINGS.iter().any(|ending| {
        tag.strip_suffix(ending)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('-'))
    })
}

/// Admit switching `name` off for `caller`. A definition that
/// is not a shipped review is anyone's to switch off.
pub(crate) fn admit_switch_off(rt: &Run, caller: &Caller, name: &str) -> Result<(), OrbitError> {
    if !is_shipped_review(name) {
        return Ok(());
    }
    let name = quote_posix_arg_if_needed(name);
    admit(
        rt,
        caller,
        &format!("An operator switches it off with `orbit auto-task toggle {name} off`."),
    )
}

/// Admit waiving failed batch `batch_id` of `name` for `caller`.
pub(super) fn admit_batch_waiver(
    rt: &Run,
    caller: &Caller,
    name: &str,
    batch_id: &str,
) -> Result<(), OrbitError> {
    let name = quote_posix_arg_if_needed(name);
    let batch_id = quote_posix_arg_if_needed(batch_id);
    admit(
        rt,
        caller,
        &format!(
            "An operator waives it with `orbit auto-task update {name} --waive-batch {batch_id} \
             --waiver-reason \"<reason>\"`."
        ),
    )
}

/// The governed decision, then the rule every operator's write is held to: a
/// caller that names an agent or model is not an operator, and neither is a
/// confined process, whatever its environment claims.
fn admit(rt: &Run, caller: &Caller, remedy: &str) -> Result<(), OrbitError> {
    rt.stored()
        .admit_operator_operation(AUTO_TASK_STOP_REVIEW_OPERATION_ID, &caller.session)
        .map_err(|error| match error {
            OrbitError::CapabilityDenied(message) => {
                OrbitError::CapabilityDenied(format!("{message} {remedy}"))
            }
            other => other,
        })?;
    let refusal = if caller.agent.is_some() || caller.model.is_some() {
        "requires an operator; this call names an agent or model"
    } else if !rt.base().is_operator_write(&caller.session) {
        "requires an operator outside a sandbox; this call comes from a confined process"
    } else {
        return Ok(());
    };
    Err(OrbitError::CapabilityDenied(format!(
        "operation '{AUTO_TASK_STOP_REVIEW_OPERATION_ID}' {refusal}. {remedy}"
    )))
}

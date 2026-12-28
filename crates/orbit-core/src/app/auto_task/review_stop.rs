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
use orbit_types::tool::ToolSessionContext;
use std::collections::BTreeSet;
use std::sync::OnceLock;

use super::DEFAULT_AUTO_TASK_FILES;
use crate::app::task::TaskAutoTaskPort;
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

/// Admit switching `name` off for the caller of `session`. A definition that
/// is not a shipped review is anyone's to switch off.
pub(super) fn admit_switch_off(
    rt: &Run,
    session: &ToolSessionContext,
    name: &str,
) -> Result<(), OrbitError> {
    if !is_shipped_review(name) {
        return Ok(());
    }
    let name = quote_posix_arg_if_needed(name);
    admit(
        rt,
        session,
        &format!("An operator switches it off with `orbit auto-task toggle {name} off`."),
    )
}

/// Admit waiving failed batch `batch_id` of `name` for the caller of `session`.
pub(super) fn admit_batch_waiver(
    rt: &Run,
    session: &ToolSessionContext,
    name: &str,
    batch_id: &str,
) -> Result<(), OrbitError> {
    let name = quote_posix_arg_if_needed(name);
    let batch_id = quote_posix_arg_if_needed(batch_id);
    admit(
        rt,
        session,
        &format!(
            "An operator waives it with `orbit auto-task update {name} --waive-batch {batch_id} \
             --waiver-reason \"<reason>\"`."
        ),
    )
}

/// The governed decision, then the rule every operator's write is held to: a
/// confined process is not an operator, whatever its environment claims.
fn admit(rt: &Run, session: &ToolSessionContext, remedy: &str) -> Result<(), OrbitError> {
    rt.stored()
        .admit_operator_operation(AUTO_TASK_STOP_REVIEW_OPERATION_ID, session)
        .map_err(|error| match error {
            OrbitError::CapabilityDenied(message) => {
                OrbitError::CapabilityDenied(format!("{message} {remedy}"))
            }
            other => other,
        })?;
    if rt.base().is_operator_write(session) {
        return Ok(());
    }
    Err(OrbitError::CapabilityDenied(format!(
        "operation '{AUTO_TASK_STOP_REVIEW_OPERATION_ID}' requires an operator outside a \
         sandbox; this call comes from a confined process. {remedy}"
    )))
}

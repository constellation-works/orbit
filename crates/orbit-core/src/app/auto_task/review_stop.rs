//! The operator's say over Orbit's own reviews: anyone may switch a shipped
//! review automation on, run it more often or append the bundled contract it
//! omits. Every other change to one, and waiving a failed delivery batch, is
//! the operator's.
//!
//! A shipped review is a default whose bundled body tags the tasks it mints as
//! a code or security review. The bundled body decides, never the workspace's
//! copy, so editing the local definition does not take it out of the rule.

use orbit_common::OrbitError;
use orbit_common::governance::authorization::AUTO_TASK_STOP_REVIEW_OPERATION_ID;
use orbit_common::process::shell::quote_posix_arg_if_needed;
use orbit_common::protocol::yaml::parse_auto_task_yaml;
use orbit_types::workflow::{AutoTaskDefinition, AutoTaskTemplate};
use std::collections::BTreeSet;
use std::sync::OnceLock;

use super::DEFAULT_AUTO_TASK_FILES;
use crate::app::task::TaskAutoTaskPort;
use crate::app::tool_call::Caller;
use crate::runtime::Run;
use orbit_automation::auto_tasks::frequency::runs_more_often;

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
        &format!("An operator switches it off with `orbit auto-task disable {name}`."),
    )
}

/// Admit `caller`'s edit of `before` into `after`. A definition that is not a
/// shipped review is anyone's to edit.
pub(super) fn admit_edit(
    rt: &Run,
    caller: &Caller,
    before: &AutoTaskDefinition,
    after: &AutoTaskDefinition,
) -> Result<(), OrbitError> {
    if !is_shipped_review(&before.name) {
        return Ok(());
    }
    let bundled =
        super::setting::rendered_bundled_body(&before.name, rt.base().workspace_base_branch())
            .and_then(|body| parse_auto_task_yaml(&body).ok());
    if only_tightens(before, after, bundled.as_ref().map(|body| &body.template)) {
        return Ok(());
    }
    let name = quote_posix_arg_if_needed(&before.name);
    admit(
        rt,
        caller,
        &format!(
            "Without operator authority a shipped review may only be switched on, run more \
             often, or given the parts of the bundled contract it omits. An operator makes any \
             other change with `orbit auto-task update {name}`."
        ),
    )
}

/// Admit adding a definition named `name`: under a shipped review's name it
/// would stand in for that review.
pub(super) fn admit_add(rt: &Run, caller: &Caller, name: &str) -> Result<(), OrbitError> {
    if !is_shipped_review(name) {
        return Ok(());
    }
    let name = quote_posix_arg_if_needed(name);
    admit(
        rt,
        caller,
        &format!("`orbit auto-task restore {name}` brings back the shipped definition."),
    )
}

/// Admit deleting `name`, which switches a shipped review off.
pub(super) fn admit_delete(rt: &Run, caller: &Caller, name: &str) -> Result<(), OrbitError> {
    if !is_shipped_review(name) {
        return Ok(());
    }
    let name = quote_posix_arg_if_needed(name);
    admit(
        rt,
        caller,
        &format!("An operator removes it with `orbit auto-task remove {name}`."),
    )
}

/// Whether `after` differs from `before` only in ways that cannot loosen the
/// review. A field not named here, including one added later, must not move.
fn only_tightens(
    before: &AutoTaskDefinition,
    after: &AutoTaskDefinition,
    bundled: Option<&AutoTaskTemplate>,
) -> bool {
    let mut allowed = before.clone();
    allowed.enabled |= after.enabled;
    if runs_more_often(&before.schedule, &after.schedule) {
        allowed.schedule = after.schedule.clone();
    }
    if let Some(bundled) = bundled {
        let (held, proposed) = (&before.template, &after.template);
        if appends_paragraphs(
            &held.description,
            &proposed.description,
            &bundled.description,
        ) {
            allowed
                .template
                .description
                .clone_from(&proposed.description);
        }
        if appends_criteria(
            &held.acceptance_criteria,
            &proposed.acceptance_criteria,
            &bundled.acceptance_criteria,
        ) {
            allowed
                .template
                .acceptance_criteria
                .clone_from(&proposed.acceptance_criteria);
        }
    }
    allowed.updated_by.clone_from(&after.updated_by);
    allowed.updated_at.clone_from(&after.updated_at);
    allowed == *after
}

/// Whether `after` is `before` followed by whole paragraphs of `bundled` that
/// `before` omits, each once.
fn appends_paragraphs(before: &str, after: &str, bundled: &str) -> bool {
    fn paragraphs(text: &str) -> impl Iterator<Item = &str> {
        text.split("\n\n")
            .map(|paragraph| paragraph.trim_matches('\n'))
            .filter(|paragraph| !paragraph.is_empty())
    }
    let Some(added) = after.strip_prefix(before) else {
        return false;
    };
    if !before.is_empty() && !added.is_empty() && !added.starts_with("\n\n") {
        return false;
    }
    let held: BTreeSet<&str> = paragraphs(before).collect();
    let shipped: BTreeSet<&str> = paragraphs(bundled).collect();
    let mut seen = BTreeSet::new();
    paragraphs(added).all(|paragraph| {
        shipped.contains(paragraph) && !held.contains(paragraph) && seen.insert(paragraph)
    })
}

/// Whether `after` is `before` followed by criteria of `bundled` that `before`
/// omits, each once.
fn appends_criteria(before: &[String], after: &[String], bundled: &[String]) -> bool {
    let Some(added) = after.strip_prefix(before) else {
        return false;
    };
    let mut seen = BTreeSet::new();
    added.iter().all(|criterion| {
        bundled.contains(criterion) && !before.contains(criterion) && seen.insert(criterion)
    })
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

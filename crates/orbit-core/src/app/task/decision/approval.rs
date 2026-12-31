//! Who releases an act: the host's `[acts]` table, under the rules no
//! configuration lowers (operator acts §5).
//!
//! While `acts.machine_approval` is `off`, the default, every act is the
//! operator's and the table is not read. Under `shadow` the operator still
//! decides; a council sits at the kind's threshold and its ballots are only
//! recorded. Under `on` the act's kind sets the threshold that releases it.
//! A call on the floor, a call that would release a proposal a tag holds for
//! a person, a press that would grant a script, and a host whose table cannot
//! be read stay the operator's whatever the table says. The
//! operator's own press is accepted under every value.

use orbit_common::OrbitError;
use orbit_common::governance::auto_task::AutoTaskVerb;
use orbit_common::governance::floor::act_call_floor_reason;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::{TaskVerb, task_id_alias_str};
use orbit_common::protocol::tool_input::optional_csv_or_string_list_alias;
use orbit_config::{ActsPolicy, ActsSettings, ConfigRoots, ResolvedConfig};
use orbit_types::task::{ActApproval, DecisionAct, MachineApproval, TaskStatus};
use serde_json::Value;
use std::borrow::Cow;

use crate::app::port::TaskAutoTask;
use crate::app::task;
use crate::app::task::ActFailure;
use crate::app::task::TaskAutoTaskPort;
use crate::app::task::pilot::{auto_approval_hold, drops_auto_approval_hold};
use crate::runtime::{Base, Host};

/// Who releases one act, and why: Orbit's own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ActRelease {
    pub(crate) approval: ActApproval,
    pub(crate) reason: String,
}

impl ActRelease {
    fn operator(reason: impl Into<String>) -> Self {
        Self {
            approval: ActApproval::Operator,
            reason: reason.into(),
        }
    }

    /// The card's `approval` entry.
    pub(crate) fn shown(&self) -> serde_json::Value {
        serde_json::json!({
            "approval": self.approval.as_str(),
            "reason": self.reason,
        })
    }
}

/// The host's `[acts]` table, read from its global configuration only: a
/// workspace file never carries one.
pub(crate) fn host_acts(rt: &Base) -> Result<ActsSettings, OrbitError> {
    host_acts_policy(rt).map(|policy| policy.acts)
}

/// The host's full effective `[acts]` policy view, read from its global
/// configuration only: a workspace file never carries one.
pub(crate) fn host_acts_policy(rt: &Base) -> Result<ActsPolicy, OrbitError> {
    ResolvedConfig::load(rt.env(), &ConfigRoots::global_only(rt.global_root()))
        .map(|config| config.snapshot.acts_policy())
}

/// Who releases `act` under `acts`, or the operator when the table could
/// not be read.
pub(crate) fn act_release(
    rt: &Host,
    acts: Result<&ActsSettings, &OrbitError>,
    act: &DecisionAct,
) -> ActRelease {
    let release = council_release(rt, acts, act);
    let shadow = acts.is_ok_and(|acts| acts.machine_approval == MachineApproval::Shadow);
    if shadow && release.approval != ActApproval::Operator {
        return ActRelease::operator(format!(
            "acts.machine_approval is shadow: a council's ballots at `{}` are only recorded",
            release.approval
        ));
    }
    release
}

/// The threshold a council sits at for `act`: the table's entry for its
/// kind under `shadow` as under `on`, and the operator wherever no council
/// may approve (the table is off or unreadable, or the act is on the
/// floor). Under `shadow` the council's approval releases nothing;
/// [`act_release`] says who does.
pub(crate) fn council_release(
    rt: &Host,
    acts: Result<&ActsSettings, &OrbitError>,
    act: &DecisionAct,
) -> ActRelease {
    let acts = match acts {
        Ok(acts) => acts,
        Err(error) => {
            return ActRelease::operator(format!(
                "the host's [acts] table could not be read: {error}"
            ));
        }
    };
    if acts.machine_approval == MachineApproval::Off {
        return ActRelease::operator("acts.machine_approval is off");
    }
    if let Some(reason) = floor_reason(rt, act) {
        return ActRelease::operator(format!(
            "{reason} stays the operator's under any [acts] table"
        ));
    }
    let kind = act.kind();
    match acts.table_entry(kind) {
        Some(entry) => ActRelease {
            approval: entry,
            reason: format!("acts.{kind} = \"{entry}\""),
        },
        None => ActRelease::operator("acts.machine_approval is off"),
    }
}

/// Refuse the call of a council-approved `act` that is on the floor now: the
/// floor holds where an act is called, whatever its approval was judged by.
/// For today's [`COUNCIL_RELEASES`] the floor reads the call's own input and
/// the definitions this binary ships, which cannot move after the ballot unless
/// Orbit is upgraded; this is for that case and for an entry whose floor reads
/// a record.
///
/// [`COUNCIL_RELEASES`]: orbit_common::governance::floor::COUNCIL_RELEASES
pub(crate) fn ensure_council_may_call(rt: &Host, act: &DecisionAct) -> Result<(), ActFailure> {
    match floor_reason(rt, act) {
        None => Ok(()),
        Some(reason) => Err(ActFailure {
            code: "caller_not_allowed".into(),
            message: format!(
                "{reason} stays the operator's under any [acts] table, so the call was not made"
            ),
        }),
    }
}

/// Why `act` is on the floor, if it is: an `orbit` call that makes authority,
/// releases a held proposal, switches off a shipped review or is not on the
/// council's list, a `script` act
/// whose approval would grant the script, or a line that names an `ORBIT_*`
/// variable, which could spell the operator override (operator acts §9,
/// stage 4). An `orbit` call is judged by the operation it resolves to; one
/// that resolves to none is on the floor. A free-form name is read after
/// the shell removes quotes and backslashes. A line whose words cannot be
/// read is on the floor too: its eligibility is not established.
fn floor_reason(rt: &Host, act: &DecisionAct) -> Option<Cow<'static, str>> {
    let reason = match act {
        DecisionAct::Orbit(act) => {
            let Ok((operation, call)) = rt
                .tool_registry()
                .resolve_tool_call(&act.tool, act.input.clone())
            else {
                return Some(Cow::Borrowed("a call that names no tool of this host"));
            };
            if let Some(reason) = held_proposal_reason(rt, &operation, &call) {
                return Some(Cow::Owned(reason));
            }
            act_call_floor_reason(&operation, &call)
                .or_else(|| shipped_review_reason(&operation, &call))
        }
        DecisionAct::Script(script) => script.grant_and_run.then_some("granting a script"),
        DecisionAct::FreeForm(act) => free_form_floor_reason(&act.command),
    };
    reason.map(Cow::Borrowed)
}

/// Why an auto-task add or update is on the floor: it switches off a review
/// Orbit ships, or does anything to one but switch it on. A council releases
/// no other change, since whether one tightens depends on the definition at
/// the time of the call. Any `enabled` that is not `true` switches off.
fn shipped_review_reason(operation: &str, call: &Value) -> Option<&'static str> {
    let adds = operation == AutoTaskVerb::Add.tool_name();
    if !adds && operation != AutoTaskVerb::Update.tool_name() {
        return None;
    }
    let name = call.get("name").and_then(Value::as_str)?.trim();
    if !TaskAutoTask.is_shipped_review(name) {
        return None;
    }
    let enabled = call.get("enabled").filter(|_| !adds);
    if enabled.is_some_and(|enabled| enabled.as_bool() != Some(true)) {
        return Some("switching off a shipped review automation");
    }
    let only_switches_on = enabled.is_some()
        && call.as_object().is_some_and(|fields| {
            fields.iter().all(|(field, value)| {
                value.is_null()
                    || ["action", "enabled", "model", "name", "workspace"].contains(&field.as_str())
            })
        });
    (!only_switches_on).then_some("changing a shipped review automation")
}

/// Why a task update is on the floor: it moves a proposal a tag holds for a
/// person out of `proposed`, or takes that tag off. Read from the task as it
/// is now, so a tag added after the raise counts. A call whose task or tags
/// cannot be read is on the floor too.
fn held_proposal_reason(rt: &Host, operation: &str, call: &Value) -> Option<String> {
    if operation != TaskVerb::Update.tool_name() {
        return None;
    }
    let moves = call.get("status").is_some_and(|status| {
        !status.is_null()
            && status.as_str().map(str::trim) != Some(TaskStatus::Proposed.to_string().as_str())
    });
    let tags = optional_csv_or_string_list_alias(call, &["tags"]).transpose();
    if !moves && tags.is_none() {
        return None;
    }
    let Some(target) = task_id_alias_str(call).and_then(|id| task::get_task(rt.stored(), id).ok())
    else {
        return Some("a task update whose task cannot be read".to_string());
    };
    if target.status != TaskStatus::Proposed {
        return None;
    }
    let hold_tags = rt.base().approval_hold_tags();
    let hold = auto_approval_hold(hold_tags, &target.tags)?;
    let untags = tags.is_some_and(|tags| {
        tags.map_or(true, |tags| {
            drops_auto_approval_hold(hold_tags, &target.tags, &tags)
        })
    });
    (moves || untags).then(|| format!("releasing a proposal tagged `{}`", hold.tag))
}

/// Why a free-form line is on the floor. Quote and backslash removal can
/// spell a reserved name the raw text does not contain. A line the reader
/// cannot finish stays on the floor, and a raw `ORBIT_` spelling keeps the
/// naming reason when the reader stops on expansion.
fn free_form_floor_reason(command: &str) -> Option<&'static str> {
    const NAMES: &str = "a line that names an ORBIT_* variable";
    const UNREAD: &str = "a line whose shell words cannot be read";
    match orbit_config::read_shell_words(command) {
        Ok(words) if words.iter().any(|word| word.contains("ORBIT_")) => Some(NAMES),
        Ok(_) => None,
        Err(_) if command.contains("ORBIT_") => Some(NAMES),
        Err(_) => Some(UNREAD),
    }
}

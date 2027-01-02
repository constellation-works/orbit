//! Who releases an act: the operator, or the act council while it is on,
//! under the rules no configuration lowers (operator acts §5).
//!
//! The council is on while the workspace's act council routine is enabled and
//! the host's `[decision.council]` lists crews. Otherwise every act is the
//! operator's. A council releases an act only when every member that sits
//! approves it. A call on the floor, a call that would release a proposal a
//! tag holds for a person, a press that would grant a script, and a host whose
//! configuration cannot be read stay the operator's whatever the council's
//! settings say. The operator's own press is always accepted.

use orbit_common::OrbitError;
use orbit_common::governance::auto_task::AutoTaskVerb;
use orbit_common::governance::floor::act_call_floor_reason;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::{TaskVerb, task_id_alias_str};
use orbit_common::protocol::tool_input::optional_csv_or_string_list_alias;
use orbit_config::{ConfigRoots, CouncilSettings, ResolvedConfig};
use orbit_types::task::{ActApproval, DecisionAct, TaskStatus};
use serde_json::Value;
use std::borrow::Cow;
use std::path::PathBuf;

use crate::app::port::{TaskAutoTask, TaskCouncilRoutine};
use crate::app::task;
use crate::app::task::ActFailure;
use crate::app::task::pilot::{auto_approval_hold, drops_auto_approval_hold};
use crate::app::task::{CouncilRoutine, TaskAutoTaskPort, TaskCouncilRoutinePort};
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

/// The act council as one check reads it: the host's settings and the
/// workspace's switch.
#[derive(Debug, Clone)]
pub(crate) struct HostCouncil {
    pub(crate) settings: CouncilSettings,
    /// The act council routine is enabled.
    pub(crate) routine_on: bool,
}

impl HostCouncil {
    /// Read the council now. Every approval, ballot and trigger check goes
    /// through here, so they share one switch.
    pub(crate) fn read(rt: &Base) -> Result<Self, OrbitError> {
        Ok(Self {
            settings: host_council_settings(rt)?,
            routine_on: TaskCouncilRoutine(rt)
                .council_routines()
                .iter()
                .any(|routine| routine.enabled),
        })
    }

    /// Why no council sits, or `None` while the council is on.
    pub(crate) fn off_reason(&self) -> Option<&'static str> {
        if !self.routine_on {
            Some("the act council is off")
        } else if self.settings.crews.is_empty() {
            Some("decision.council.crews lists no crew")
        } else {
            None
        }
    }
}

/// The act council as the operator surfaces show it.
#[derive(Debug, Clone)]
pub struct CouncilStatus {
    /// The host's `[decision.council]` settings.
    pub settings: CouncilSettings,
    /// The file that holds them: the global `config.toml`.
    pub config_path: PathBuf,
    /// The bound workspace's council routines.
    pub routines: Vec<CouncilRoutine>,
    /// Why no council sits; absent while the council is on.
    pub off_reason: Option<&'static str>,
}

/// The act council's settings, its switch and whether it sits now.
pub(crate) fn council_status(rt: &Base) -> Result<CouncilStatus, OrbitError> {
    let council = HostCouncil::read(rt)?;
    let off_reason = council.off_reason();
    Ok(CouncilStatus {
        settings: council.settings,
        config_path: rt.global_root().join("config.toml"),
        routines: TaskCouncilRoutine(rt).council_routines(),
        off_reason,
    })
}

/// The host's `[decision.council]` table, read from its global configuration
/// only: a workspace file never carries one.
pub(crate) fn host_council_settings(rt: &Base) -> Result<CouncilSettings, OrbitError> {
    ResolvedConfig::load(rt.env(), &ConfigRoots::global_only(rt.global_root()))
        .map(|config| config.snapshot.council())
}

/// Who releases `act`: the council's unanimous vote, or the operator
/// wherever no council may approve (the council is off or unreadable, or the
/// act is on the floor).
pub(crate) fn act_release(
    rt: &Host,
    council: Result<&HostCouncil, &OrbitError>,
    act: &DecisionAct,
) -> ActRelease {
    let council = match council {
        Ok(council) => council,
        Err(error) => {
            return ActRelease::operator(format!(
                "the host's [decision.council] settings could not be read: {error}"
            ));
        }
    };
    if let Some(reason) = council.off_reason() {
        return ActRelease::operator(reason);
    }
    if let Some(reason) = floor_reason(rt, act) {
        return ActRelease::operator(format!(
            "{reason} stays the operator's whatever the council's settings say"
        ));
    }
    ActRelease {
        approval: ActApproval::All,
        reason: "the act council is on: every member that sits must approve".to_string(),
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
                "{reason} stays the operator's whatever the council's settings say, so the call was not made"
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

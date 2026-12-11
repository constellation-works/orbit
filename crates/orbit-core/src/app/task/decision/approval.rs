//! Who releases an act: the host's `[acts]` table, under the rules no
//! configuration lowers (operator acts §5).
//!
//! While `acts.machine_approval` is `off`, the default, every act is the
//! operator's and the table is not read. Under `shadow` the operator still
//! decides; a council sits at the kind's threshold and its ballots are only
//! recorded. Under `on` the act's kind sets the threshold that releases it.
//! A call on the floor, a press that would grant a script, and a host whose
//! table cannot be read stay the operator's whatever the table says. The
//! operator's own press is accepted under every value.

use orbit_common::OrbitError;
use orbit_common::governance::consensus_policy::{act_floor_reason, call_inputs};
use orbit_config::{ActsSettings, ConfigRoots, ResolvedConfig};
use orbit_types::task::{ActApproval, DecisionAct, MachineApproval};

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
    ResolvedConfig::load(rt.env(), &ConfigRoots::global_only(rt.global_root()))
        .map(|config| config.snapshot.acts())
}

/// Who releases `act` under `acts`, or the operator when the table could
/// not be read. `grants_script` is whether approving a `script` act would
/// first grant the script ("Grant and run").
pub(crate) fn act_release(
    rt: &Host,
    acts: Result<&ActsSettings, &OrbitError>,
    act: &DecisionAct,
    grants_script: bool,
) -> ActRelease {
    let release = council_release(rt, acts, act, grants_script);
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
    grants_script: bool,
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
    if let Some(reason) = floor_reason(rt, act, grants_script) {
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

/// Why `act` is on the floor, if it is: an `orbit` call that makes
/// authority, a `script` act whose approval would grant the script, or a
/// line that names an `ORBIT_*` variable, which could spell the operator
/// override (operator acts §9, stage 4).
fn floor_reason(rt: &Host, act: &DecisionAct, grants_script: bool) -> Option<&'static str> {
    match act {
        DecisionAct::Orbit(act) => {
            let (operation, call) = rt
                .tool_registry()
                .resolve_tool_call(&act.tool, act.input.clone())
                .unwrap_or_else(|_| (act.tool.clone(), act.input.clone()));
            act_floor_reason(&operation, &call_inputs(&operation, &call))
        }
        DecisionAct::Script(_) => grants_script.then_some("granting a script"),
        DecisionAct::FreeForm(act) => act
            .command
            .contains("ORBIT_")
            .then_some("a line that names an ORBIT_* variable"),
    }
}

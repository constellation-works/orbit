//! The guarded tool families a resident cycle's live grant puts in its tool
//! list. Core still decides every call: the cycle guard checks the live
//! grant, the workspace scope and the recovery gates when the call arrives.

use orbit_types::workflow::ResidentRight;

use crate::OrbitRuntime;

/// The shipped activity one resident cycle runs.
const RESIDENT_CYCLE_ACTIVITY: &str = "resident_cycle";

const WORKFLOW_TOOL: &str = "orbit.workflow";

const RECOVER_TOOL: &str = "orbit.task.recover";

const ANSWER_TOOL: &str = "orbit.decision.answer";

/// Discover the families reached by this launch's own live cycle.
/// The provider's input and its task selectors carry no grant authority.
pub(crate) fn resident_cycle_granted_tools(
    rt: &OrbitRuntime,
    run_id: &str,
    activity: &str,
) -> Vec<String> {
    if activity != RESIDENT_CYCLE_ACTIVITY {
        return Vec::new();
    }
    super::guard::live_cycle_home_grant_local(rt.stored(), run_id)
        .filter(|(_, grant)| !grant.observe_only)
        .map_or_else(Vec::new, |(_, grant)| {
            let mut tools = tools_of_rights(&grant.rights);
            let seated = crate::app::notice::resident_cycle_mandate_of_run(rt.stored(), run_id)
                .ok()
                .and_then(|id| {
                    super::resident_mandate_from_artifact(rt, &id)
                        .ok()?
                        .ok()?
                        .seat
                })
                .is_some();
            if seated && !tools.iter().any(|tool| tool == ANSWER_TOOL) {
                tools.push(ANSWER_TOOL.to_string());
                tools.sort();
            }
            tools
        })
}

/// The tool families a right reaches: `dispatch` ships, re-pilots and requeues,
/// `merge` lands, `refresh` refreshes, `recover` resumes a delivery or
/// recovers an abandoned claim, and `answer_triage` answers a qualifying
/// final-recovery triage request. `jobs` invokes and cancels pipeline runs.
/// `config` sets one configuration key.
/// Promotion, `accept_shortfall` (`orbit.task.update` to `done`) and
/// `archive_superseded` (`orbit.task.update` to `archived`) use tools every
/// cycle already has; `plugin_upgrade` reaches no tool, so no cycle
/// installs or upgrades a workspace plugin.
fn tools_of_right(right: ResidentRight) -> &'static [&'static str] {
    match right {
        ResidentRight::Dispatch => &[WORKFLOW_TOOL, RECOVER_TOOL],
        ResidentRight::Merge | ResidentRight::Refresh => &[WORKFLOW_TOOL],
        ResidentRight::Recover => &[RECOVER_TOOL],
        ResidentRight::AnswerTriage => &[ANSWER_TOOL],
        ResidentRight::Jobs => &["orbit.pipeline.invoke", "orbit.pipeline.cancel"],
        ResidentRight::AutoTask => &["orbit.auto_task.add", "orbit.auto_task.update"],
        ResidentRight::Config => &["orbit.config.set"],
        ResidentRight::Promote
        | ResidentRight::PromoteHeld
        | ResidentRight::AcceptShortfall
        | ResidentRight::ArchiveSuperseded
        | ResidentRight::PluginUpgrade => &[],
    }
}

/// The guarded tool families these rights reach, deduplicated, in a stable order.
fn tools_of_rights(rights: &[ResidentRight]) -> Vec<String> {
    let mut tools: Vec<String> = Vec::new();
    for tool in rights.iter().flat_map(|right| tools_of_right(*right)) {
        if !tools.iter().any(|existing| existing == tool) {
            tools.push((*tool).to_string());
        }
    }
    tools.sort();
    tools
}

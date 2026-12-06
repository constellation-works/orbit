//! The activity tool and process policy envelope a provider subprocess
//! receives, including claimed-mode tool denial and live experiment arms'
//! tool deltas.

use orbit_common::env_vars;
/// Process-policy envelope stamped for the current activity and removed from
/// anything the outer process forwarded. [ORB-13427]
use orbit_common::env_vars::ORBIT_PROC_ALLOWED_PROGRAMS as PROC_ALLOWED_PROGRAMS_ENV;
use orbit_common::env_vars::ORBIT_PROC_DISALLOWED_PROGRAMS as PROC_DISALLOWED_PROGRAMS_ENV;
use orbit_common::env_vars::ORBIT_PROC_PROGRAM_POLICY as PROC_PROGRAM_POLICY_ENV;
use orbit_common::security::child_env::{
    ACTIVITY_DEADLINE_ENV, ACTIVITY_MCP_TOOLSETS_ENV, ACTIVITY_NAME_ENV, ACTIVITY_TOOL_POLICY_ENV,
    ACTIVITY_TOOLS_DENY_ENV,
};
use orbit_types::policy::UNRESTRICTED_FS_PROFILE;
use orbit_types::tool::{AGENT_CONTRACT_TOOLS, CLAIMED_MODE_DENIED_TOOLS};
use orbit_types::workflow::activity_job::{
    ActivityToolPolicyMode, AgentLoopSpec, MUTATING_TOOLS, is_response_correction_mutating_tool,
};
use orbit_types::workflow::{
    AGENT_IMPLEMENT_ACTIVITY, AGENT_REVIEW_REPAIR_ACTIVITY, ExperimentActivityOverlay,
    ExperimentOverlayRecord, PR_CONFLICT_RECOVERY_ACTIVITY, STEP_FAILURE_RECOVERY_ACTIVITY,
    TASK_PILOT_ACTIVITY, tool_allowed, tools_allowed_by_disallow_list,
};

use super::super::super::dispatcher::DispatchError;
use crate::context::{Recovery, ResolvedActivityTools};

/// Legacy-allowlist entry a deny-mode run stamps when its disallow list covers
/// every registered tool. It names no tool, so an MCP server that predates
/// deny mode refuses every call instead of reading an empty
/// `ORBIT_ACTIVITY_TOOLS` as unrestricted.
const NO_CALLABLE_TOOLS_ENTRY: &str = "orbit.activity-policy.none";

/// The tools one invocation may call, with claimed mode applied.
pub(super) struct ActivityToolGrant {
    pub(super) tool_policy: ActivityToolPolicyMode,
    pub(super) tool_disallow_list: Option<Vec<String>>,
    pub(super) activity_tools: ResolvedActivityTools,
}

/// The tool policy an unclaimed dispatch of an activity enforces and the
/// resident families it advertises, composed as dispatch composes them
/// (without experiment arms).
#[cfg(feature = "test-support")]
pub struct ComposedActivityToolPolicy {
    /// The disallow list the child and its broker enforce; `None` in
    /// allowlist mode.
    pub disallow_list: Option<Vec<String>>,
    /// The concrete callable set.
    pub effective_tools: Vec<String>,
    /// The resident families the agent envelope lists.
    pub advertised_resident_tools: Vec<String>,
}

/// Last pre-migration shipped program lists. An older MCP server understands
/// only `ORBIT_PROC_ALLOWED_PROGRAMS`, so these preserve the old bound while
/// a new orchestrator and an old server coexist. Custom deny-mode activities
/// have no old behavior to preserve and fail closed in that window.
fn legacy_program_allowlist_for_mcp(activity: &str, disallowed: &[String]) -> Option<&'static str> {
    const SHIPPED_DISALLOWED: &[&str] = &[
        "sudo",
        "su",
        "doas",
        "pkexec",
        "ssh",
        "scp",
        "sftp",
        "rsync",
        "nc",
        "ncat",
        "netcat",
        "socat",
        "systemctl",
        "loginctl",
        "shutdown",
        "reboot",
        "mount",
        "umount",
        "chroot",
        "nsenter",
        "unshare",
        "docker",
        "podman",
    ];
    if !disallowed
        .iter()
        .map(String::as_str)
        .eq(SHIPPED_DISALLOWED.iter().copied())
    {
        return None;
    }
    match activity {
        AGENT_IMPLEMENT_ACTIVITY | AGENT_REVIEW_REPAIR_ACTIVITY => Some(concat!(
            "git,make,rg,orbit,bash,sh,cat,ls,find,sed,awk,grep,jq,",
            "cargo,rustc,rustfmt,node,npm,npx,pnpm,yarn,bun,deno,",
            "python,python3,uv,poetry,pytest,ruff,mypy,go,gofmt,",
            "java,javac,mvn,gradle,dotnet,cc,c++,clang,clang++,gcc,g++,",
            "cmake,ctest,ninja,swift,ruby,bundle,rake"
        )),
        PR_CONFLICT_RECOVERY_ACTIVITY => Some("cargo,git,make,orbit,rg"),
        STEP_FAILURE_RECOVERY_ACTIVITY => Some("git,gh,orbit,rg"),
        TASK_PILOT_ACTIVITY => Some("git,rg"),
        _ => None,
    }
}

/// The activity tool policy envelope for one managed agent.
///
/// Allowlist mode stamps only `ORBIT_ACTIVITY_TOOLS`, byte-for-byte what it
/// always has. Deny mode adds the policy marker, its disallow list, and the
/// activity name, and still stamps `ORBIT_ACTIVITY_TOOLS` as the concrete
/// callable set so an older MCP server enforces an equivalent allowlist.
pub fn activity_tool_policy_env(
    activity_name: &str,
    disallow_list: Option<&[String]>,
    effective_tools: &[String],
) -> Vec<(String, String)> {
    let Some(disallow_list) = disallow_list else {
        return vec![(
            env_vars::ORBIT_ACTIVITY_TOOLS.to_string(),
            effective_tools.join(","),
        )];
    };
    let allowlist = if effective_tools.is_empty() {
        NO_CALLABLE_TOOLS_ENTRY.to_string()
    } else {
        effective_tools.join(",")
    };
    vec![
        (env_vars::ORBIT_ACTIVITY_TOOLS.to_string(), allowlist),
        (
            ACTIVITY_TOOL_POLICY_ENV.to_string(),
            ActivityToolPolicyMode::Deny.as_str().to_string(),
        ),
        (ACTIVITY_TOOLS_DENY_ENV.to_string(), disallow_list.join(",")),
        (ACTIVITY_NAME_ENV.to_string(), activity_name.to_string()),
    ]
}

/// The activity's deny list, extended with [`CLAIMED_MODE_DENIED_TOOLS`] in
/// claimed mode. An allowlisted activity keeps `None` here and has the same
/// tools removed from its resolved allowlist instead.
pub(super) fn claimed_tool_disallow_list(
    declared: Option<&[String]>,
    claimed: bool,
) -> Option<Vec<String>> {
    let mut list = declared?.to_vec();
    if claimed {
        for tool in CLAIMED_MODE_DENIED_TOOLS {
            if !list.iter().any(|existing| existing == tool) {
                list.push((*tool).to_string());
            }
        }
    }
    Some(list)
}

/// Resolve the activity's tool grant for these tasks, removing
/// [`CLAIMED_MODE_DENIED_TOOLS`] in claimed mode. The deny list the child
/// enforces drops the operator-granted names the host lifted.
pub(super) fn resolve_activity_tool_grant(
    host: &(impl Recovery + ?Sized),
    spec: &AgentLoopSpec,
    run_id: &str,
    activity_name: &str,
    claimed: bool,
    task_ids: &[String],
) -> Result<ActivityToolGrant, DispatchError> {
    let tool_policy = spec.tool_policy_mode();
    let mut tool_disallow_list =
        claimed_tool_disallow_list(spec.tool_disallow_list.as_deref(), claimed);
    let mut activity_tools = match tool_disallow_list.as_deref() {
        Some(disallow_list) => {
            let discovery_run = (!claimed && spec.response_correction.is_none()).then_some(run_id);
            host.resolve_activity_tool_denials(
                discovery_run,
                task_ids,
                activity_name,
                disallow_list,
            )?
        }
        None => host.resolve_activity_tools(task_ids, &spec.tools)?,
    };
    if let Some(disallow_list) = tool_disallow_list.as_mut() {
        lift_granted_denials(disallow_list, &mut activity_tools, claimed);
        // A host switch that suppressed a tool from the effective baseline
        // must also deny it to the child: deny mode ignores the legacy
        // allowlist, so the removal alone would leave the tool callable.
        // Added after the granted lift, so a grant cannot re-open it.
        for tool in &activity_tools.suppressed_tools {
            if !tool_allowed(tool, disallow_list) {
                disallow_list.push(tool.clone());
            }
        }
    }
    drop_mutating_tools_for_response_correction(
        host,
        spec,
        activity_name,
        task_ids,
        &mut activity_tools,
        tool_disallow_list.as_mut(),
    )?;
    if claimed && tool_disallow_list.is_none() {
        restrict_allowlist(
            host,
            &mut activity_tools,
            activity_name,
            task_ids,
            CLAIMED_MODE_DENIED_TOOLS,
        )?;
    }
    Ok(ActivityToolGrant {
        tool_policy,
        tool_disallow_list,
        activity_tools,
    })
}

/// Keep only the resident families the enforced disallow list leaves
/// callable, so the agent is never advertised a family its broker refuses.
pub(super) fn advertise_resident_tools(
    activity_tools: &mut ResolvedActivityTools,
    disallow_list: Option<&[String]>,
) {
    if let Some(disallow_list) = disallow_list {
        activity_tools
            .resident_tools
            .retain(|tool| !tool_allowed(tool, disallow_list));
    }
}

/// Compose an unclaimed `run_id` dispatch's tool policy for `spec`.
#[cfg(feature = "test-support")]
pub fn composed_activity_tool_policy(
    host: &(impl Recovery + ?Sized),
    spec: &AgentLoopSpec,
    run_id: &str,
    activity_name: &str,
    task_ids: &[String],
) -> Result<ComposedActivityToolPolicy, DispatchError> {
    let mut grant =
        resolve_activity_tool_grant(host, spec, run_id, activity_name, false, task_ids)?;
    advertise_resident_tools(
        &mut grant.activity_tools,
        grant.tool_disallow_list.as_deref(),
    );
    Ok(ComposedActivityToolPolicy {
        disallow_list: grant.tool_disallow_list,
        effective_tools: grant.activity_tools.effective_tools,
        advertised_resident_tools: grant.activity_tools.resident_tools,
    })
}

/// A `response_correction` activity must never receive a built-in mutating
/// tool, however its grant was composed. Asset load already refuses such a
/// tool in the activity's own list, but a task's `required_tools` are only
/// admitted at run time and, in allowlist mode, are added to the baseline
/// without that check. Drop a mutating requirement here, with an
/// omitted-requirement note like the one a deny-mode non-implementer records,
/// and strip any mutating name (including one a wildcard baseline covers)
/// from the effective grant. Deny mode keeps its existing behaviour: the host
/// already refused or dropped a covered requirement, and this only re-denies
/// the mutating names to the child. Activities without `response_correction`
/// are untouched.
fn drop_mutating_tools_for_response_correction(
    host: &(impl Recovery + ?Sized),
    spec: &AgentLoopSpec,
    activity_name: &str,
    task_ids: &[String],
    activity_tools: &mut ResolvedActivityTools,
    tool_disallow_list: Option<&mut Vec<String>>,
) -> Result<(), DispatchError> {
    if spec.response_correction.is_none() {
        return Ok(());
    }
    for tool in &activity_tools.requested_tools {
        if is_response_correction_mutating_tool(tool) {
            let note = format!(
                "required tool `{tool}` dropped from requested_tools: the activity declares response_correction, so a task's required_tools cannot grant a mutating tool to it"
            );
            tracing::warn!("{note}");
            if !activity_tools.omitted_requirement_notes.contains(&note) {
                activity_tools.omitted_requirement_notes.push(note);
            }
        }
    }
    activity_tools
        .granted_tools
        .retain(|tool| !is_response_correction_mutating_tool(tool));
    match tool_disallow_list {
        Some(disallow_list) => {
            for tool in MUTATING_TOOLS {
                if !tool_allowed(tool, disallow_list) {
                    disallow_list.push((*tool).to_string());
                }
            }
            activity_tools
                .requested_tools
                .retain(|tool| !is_response_correction_mutating_tool(tool));
            narrow_callable_tools(&mut activity_tools.effective_tools, disallow_list);
        }
        None => {
            restrict_allowlist(
                host,
                activity_tools,
                activity_name,
                task_ids,
                MUTATING_TOOLS,
            )?;
        }
    }
    Ok(())
}

/// Removes the granted names the host lifted from the disallow list the child
/// enforces, so a call reaches the downstream gates instead of the deny list.
/// A lift never covers a claimed-mode denial: in claimed mode such a name
/// leaves the lifted and callable sets and stays denied.
fn lift_granted_denials(
    disallow_list: &mut Vec<String>,
    activity_tools: &mut ResolvedActivityTools,
    claimed: bool,
) {
    if claimed {
        let claimed_denied = |tool: &String| CLAIMED_MODE_DENIED_TOOLS.contains(&tool.as_str());
        let refused = activity_tools
            .granted_tools
            .iter()
            .filter(|tool| claimed_denied(tool))
            .cloned()
            .collect::<Vec<_>>();
        activity_tools
            .granted_tools
            .retain(|tool| !claimed_denied(tool));
        activity_tools
            .effective_tools
            .retain(|tool| !refused.contains(tool));
    }
    disallow_list.retain(|entry| !activity_tools.granted_tools.contains(entry));
}

/// Applies live experiment arms' tool deltas after the activity's grant:
/// first each arm's removals, then its additions. A removal never takes a
/// task's required or lifted granted tool or an [`AGENT_CONTRACT_TOOLS`]
/// entry; an addition never overrides the activity's disallow list or the
/// claimed-mode denial.
/// Returns what each arm's dispatch actually received.
pub(super) fn apply_experiment_tool_overlays(
    host: &(impl Recovery + ?Sized),
    grant: &mut ActivityToolGrant,
    overlays: &[ExperimentActivityOverlay],
    activity_name: &str,
    claimed: bool,
    task_ids: &[String],
) -> Result<Vec<ExperimentOverlayRecord>, DispatchError> {
    let mut records = Vec::with_capacity(overlays.len());
    for overlay in overlays {
        let callable_before = grant.activity_tools.effective_tools.clone();
        let removals = overlay
            .tools_remove
            .iter()
            .map(String::as_str)
            .filter(|tool| {
                let removal = [(*tool).to_string()];
                !AGENT_CONTRACT_TOOLS
                    .iter()
                    .any(|contract| tool_allowed(contract, &removal))
                    && !grant
                        .activity_tools
                        .requested_tools
                        .iter()
                        .chain(&grant.activity_tools.granted_tools)
                        .any(|required| tool_allowed(required, &removal))
            })
            .collect::<Vec<_>>();
        match grant.tool_disallow_list.as_mut() {
            Some(disallow_list) => {
                for tool in &removals {
                    if !tool_allowed(tool, disallow_list) {
                        disallow_list.push((*tool).to_string());
                    }
                }
                narrow_callable_tools(&mut grant.activity_tools.effective_tools, disallow_list);
            }
            None if !removals.is_empty() => restrict_allowlist(
                host,
                &mut grant.activity_tools,
                activity_name,
                task_ids,
                &removals,
            )?,
            None => {}
        }
        let mut added = Vec::new();
        for tool in &overlay.tools_add {
            let refused = (claimed && CLAIMED_MODE_DENIED_TOOLS.contains(&tool.as_str()))
                || grant
                    .tool_disallow_list
                    .as_deref()
                    .is_some_and(|disallow_list| tool_allowed(tool, disallow_list));
            let effective = &mut grant.activity_tools.effective_tools;
            if refused {
                tracing::warn!(
                    experiment = %overlay.experiment,
                    arm = %overlay.arm,
                    tool = %tool,
                    "experiment arm addition not applied: `{activity_name}` may not call it"
                );
                continue;
            }
            if !tool_allowed(tool, effective) {
                effective.retain(|entry| entry != NO_CALLABLE_TOOLS_ENTRY);
                effective.push(tool.clone());
            }
            if !tool_allowed(tool, &callable_before) {
                added.push(tool.clone());
            }
        }
        let removed = removals
            .iter()
            .filter(|tool| {
                tool_allowed(tool, &callable_before)
                    && !tool_allowed(tool, &grant.activity_tools.effective_tools)
            })
            .map(|tool| (*tool).to_string())
            .collect::<Vec<_>>();
        let has_effect = !added.is_empty()
            || !overlay.skills.is_empty()
            || !removed.is_empty()
            || overlay.instruction.is_some()
            || overlay.suppress_default_instructions
            || overlay.memory.is_some();
        if has_effect {
            records.push(ExperimentOverlayRecord::received(overlay, added, removed));
        }
    }
    Ok(records)
}

/// Re-derive a deny-mode run's callable set after `disallow_list` grew: a
/// family it now covers only partly is replaced by its remaining
/// `family:action` names, and a fully covered name is dropped.
fn narrow_callable_tools(effective_tools: &mut Vec<String>, disallow_list: &[String]) {
    *effective_tools =
        tools_allowed_by_disallow_list(disallow_list, effective_tools.iter().map(String::as_str));
}

/// Removes `denied` from an allowlisted activity's grant.
///
/// A wildcard entry that covers a denied tool is replaced by the registered
/// tools it matches, minus the denied ones. An allowlist the removal empties
/// is stamped [`NO_CALLABLE_TOOLS_ENTRY`], because an empty
/// `ORBIT_ACTIVITY_TOOLS` is read as unrestricted.
fn restrict_allowlist(
    host: &(impl Recovery + ?Sized),
    activity_tools: &mut ResolvedActivityTools,
    activity_name: &str,
    task_ids: &[String],
    denied: &[&str],
) -> Result<(), DispatchError> {
    let is_denied = |tool: &str| denied.contains(&tool);
    let denied_list = denied
        .iter()
        .map(|tool| (*tool).to_string())
        .collect::<Vec<_>>();
    let covers_denied = |entry: &String| {
        denied
            .iter()
            .any(|denied| tool_allowed(denied, std::slice::from_ref(entry)))
    };
    let mut registered: Option<Vec<String>> = None;
    for (callable_set, tools) in [
        (false, &mut activity_tools.requested_tools),
        (true, &mut activity_tools.effective_tools),
    ] {
        let mut restricted: Vec<String> = Vec::with_capacity(tools.len());
        for entry in tools.iter() {
            let expanded: Vec<String> = if !covers_denied(entry) {
                vec![entry.clone()]
            } else if is_denied(entry) {
                Vec::new()
            } else {
                if registered.is_none() {
                    registered = Some(
                        host.resolve_activity_tool_denials(None, task_ids, activity_name, &[])?
                            .effective_tools,
                    );
                }
                // A family the denial covers only partly stays as its
                // remaining `family:action` names.
                tools_allowed_by_disallow_list(
                    &denied_list,
                    registered.iter().flatten().map(String::as_str),
                )
                .into_iter()
                .filter(|tool| tool_allowed(tool, std::slice::from_ref(entry)))
                .collect()
            };
            for tool in expanded {
                if !restricted.contains(&tool) {
                    restricted.push(tool);
                }
            }
        }
        let emptied = restricted.is_empty() && !tools.is_empty();
        *tools = restricted;
        if emptied && callable_set {
            tools.push(NO_CALLABLE_TOOLS_ENTRY.to_string());
        }
    }
    Ok(())
}

/// This activity's tool and process policy envelope followed by its
/// filesystem profile name, in the order the child environment stamps them.
pub(super) fn activity_policy_env(
    spec: &AgentLoopSpec,
    activity_name: &str,
    tool_disallow_list: Option<&[String]>,
    effective_tools: &[String],
    fs_profile: Option<&str>,
) -> Vec<(String, String)> {
    let mut env = activity_tool_policy_env(activity_name, tool_disallow_list, effective_tools);
    if let Some(programs) = spec.proc_allowed_programs.as_deref() {
        env.push((PROC_ALLOWED_PROGRAMS_ENV.to_string(), programs.join(",")));
    }
    if let Some(programs) = spec.proc_disallowed_programs.as_deref() {
        // An older nested MCP server ignores the deny marker and still reads
        // only this allowlist. Preserve each shipped activity's last legacy
        // bound during a mixed-version deploy; a new server uses deny mode.
        env.push((
            PROC_ALLOWED_PROGRAMS_ENV.to_string(),
            legacy_program_allowlist_for_mcp(activity_name, programs)
                .unwrap_or_default()
                .to_string(),
        ));
        env.push((PROC_PROGRAM_POLICY_ENV.to_string(), "deny".to_string()));
        env.push((PROC_DISALLOWED_PROGRAMS_ENV.to_string(), programs.join(",")));
    }
    env.push((
        env_vars::ORBIT_ACTIVITY_FS_PROFILE.to_string(),
        resolved_activity_fs_profile_name(fs_profile).to_string(),
    ));
    env
}

/// The envelope allowlist forwards an outer run's activity and process
/// policy names. An allowlist-mode run stamps no deny-mode names of its
/// own, so an inherited tool-deny marker would swap this run's tool
/// allowlist for the outer disallow list [ORB-13315], and an inherited
/// program-deny marker would make `proc.spawn` admit programs outside this
/// run's allowlist [ORB-13427]. Drop those inherited names before this
/// activity's envelope is stamped. A deny-mode activity restamps its marker,
/// its list (including an explicit empty list), and the legacy MCP allowlist.
/// An outer run's activity deadline and MCP toolsets are dropped too: every
/// invocation stamps its own.
pub(super) fn drop_inherited_policy_env(child_env: &mut Vec<(String, String)>) {
    child_env.retain(|(key, _)| {
        ![
            ACTIVITY_TOOL_POLICY_ENV,
            ACTIVITY_TOOLS_DENY_ENV,
            ACTIVITY_NAME_ENV,
            ACTIVITY_DEADLINE_ENV,
            ACTIVITY_MCP_TOOLSETS_ENV,
            PROC_ALLOWED_PROGRAMS_ENV,
            PROC_PROGRAM_POLICY_ENV,
            PROC_DISALLOWED_PROGRAMS_ENV,
        ]
        .contains(&key.as_str())
    });
}

fn resolved_activity_fs_profile_name(fs_profile: Option<&str>) -> &str {
    fs_profile.unwrap_or(UNRESTRICTED_FS_PROFILE)
}

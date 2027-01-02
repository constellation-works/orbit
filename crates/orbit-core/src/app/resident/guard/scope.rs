//! Which workspaces and tools a resident cycle's call may reach, and the call classes.

use chrono::Utc;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::workflow::{RESIDENT_CYCLE_JOB, ResidentCycleGrant, ResidentRight};
use serde_json::Value;
use std::collections::BTreeSet;

use super::action::ResidentActionTicket;
use super::grant::{
    ensure_named_workspaces_in_scope, refuse_act_routed_job, refused, require_right,
};
use crate::app::notice::resident_cycle_mandate_of_run;
use crate::app::resident::cycle::live_run_grant;
use crate::app::run::show_job_run_observed;
use crate::app::task;
use crate::runtime::authorization::is_drain_claims_read;
use crate::runtime::workspace::catalog::{FederatedWorkspaceTarget, WorkspaceScope};
use crate::runtime::{Base, Run, Stored};

/// What a tool call needs from a resident cycle's grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResidentCallClass {
    /// Changes nothing.
    Read,
    /// A write every cycle may make (file a proposed task, comment, raise a
    /// decision, post a notice, write its checkpoint).
    Open,
    /// A write that needs this right.
    Gated(ResidentRight),
    /// A backlog move whose right depends on the task under its write lock.
    PromoteTask,
    /// Moving a task to `done`: needs the `merge` right, or `accept_shortfall`
    /// when the call accepts a held task's shortfall, and no open pull
    /// request recorded for the task.
    CompleteTask,
    /// Moving a task to `archived`: needs the `archive_superseded` right and
    /// no open pull request recorded for the task.
    ArchiveTask,
    /// Moving a task to `review`: refused, naming the route that does it.
    Handoff,
    /// A write a cycle raises as an `orbit` act (a configuration key, an
    /// auto-task definition): refused, naming that route.
    ActRoute,
    /// A write no resident cycle may make.
    Refused,
}

/// Where an admitted call stands.
#[derive(Debug)]
pub(crate) enum ResidentCallAdmission {
    /// Not a resident cycle call, or a read: run it as usual.
    Proceed,
    /// A ledgered write: run it, then report the result with this ticket.
    Ledgered(ResidentActionTicket),
    /// The dead cycle already did this: answer without running it.
    AlreadyDone(Value),
}

/// The tool and input of one call.
#[derive(Clone, Copy)]
pub(super) struct ResidentCall<'a> {
    pub(super) tool: &'a str,
    pub(super) input: &'a Value,
}

/// What a live resident cycle's grant lets its attention read show.
pub(crate) struct ResidentAttentionScope {
    /// Canonical IDs of the workspaces the cycle reads runtime attention for:
    /// its mandate's own workspace and the ones its frozen grant covers.
    pub(crate) workspaces: BTreeSet<String>,
    /// Whether the grant holds `recover`, without which the claim inspection
    /// (`orbit.drain.claims`) refuses the cycle.
    pub(crate) reads_claims: bool,
}

/// Where a brokered write that may reach another covered workspace goes,
/// resolved read-only before it is reserved.
pub(crate) struct ResidentWriteDestination {
    /// The destination's workspace id, as its reservation names it.
    workspace_id: String,
    /// The covered workspace to open, or `None` for the run's own.
    covered: Option<FederatedWorkspaceTarget>,
}

impl ResidentWriteDestination {
    /// The destination's workspace id, as its reservation names it.
    pub(crate) fn workspace_id(&self) -> &str {
        &self.workspace_id
    }
}

/// Resolve, without opening or writing anything, where a brokered write goes:
/// `None` when the input names no workspace, so it writes the run's own.
/// Checks the home grant, the right and the mandate's coverage; a selector
/// that resolves to no single covered owner on this host is refused.
pub(crate) fn resolve_resident_write_destination(
    rt: &Stored,
    run_id: &str,
    tool: &str,
    right: ResidentRight,
    input: &Value,
) -> Result<Option<ResidentWriteDestination>, OrbitError> {
    let Some(selector) = orbit_common::protocol::tool_input::optional_string(input, "workspace")?
    else {
        return Ok(None);
    };
    let (home_ids, grant) = live_cycle_home_grant_local(rt, run_id)
        .ok_or_else(|| refused("resident_cycle_stale", "no live resident cycle"))?;
    let in_home = !resident_workspace_ids(rt, &selector)?.is_disjoint(&home_ids);
    let allowed = covered_workspaces_from_grant(rt, home_ids, &grant)?;
    ensure_named_workspaces_in_scope(rt, &allowed, input)?;
    refuse_act_routed_job(tool, input)?;
    require_right(&grant, tool, right)?;
    if in_home {
        return Ok(Some(ResidentWriteDestination {
            workspace_id: rt.base().workspace_id()?,
            covered: None,
        }));
    }
    let catalog = rt
        .workspace_catalog()
        .ok_or_else(|| refused("resident_scope_refused", "no registered workspace catalog"))?;
    let targets = catalog.resolve_scope(&WorkspaceScope::Selectors(vec![selector.clone()]))?;
    let [target] = targets.as_slice() else {
        return Err(refused(
            "resident_scope_refused",
            "the call requires one local owner workspace",
        ));
    };
    if !allowed.contains(&target.workspace_id) {
        return Err(refused(
            "resident_scope_refused",
            format!("workspace `{selector}` is outside the resident mandate's authority"),
        ));
    }
    Ok(Some(ResidentWriteDestination {
        workspace_id: target.workspace_id.clone(),
        covered: Some(target.clone()),
    }))
}

/// Open the workspace a brokered write goes to, resolving it again inside the
/// call: refused unless it is the destination `reserved` names, so a registry
/// that changed since the reservation cannot send the write elsewhere.
pub(crate) fn open_resident_write_destination(
    rt: &Run,
    run_id: &str,
    tool: &str,
    right: ResidentRight,
    input: &Value,
    reserved: Option<&str>,
) -> Result<Run, OrbitError> {
    let destination = resolve_resident_write_destination(rt.stored(), run_id, tool, right, input)?;
    let resolved = destination
        .as_ref()
        .map(ResidentWriteDestination::workspace_id);
    if resolved != reserved {
        return Err(refused(
            "resident_scope_refused",
            format!(
                "the write resolves to workspace {} now, not the reserved {}",
                resolved.unwrap_or("(the run's own)"),
                reserved.unwrap_or("(the run's own)")
            ),
        ));
    }
    let Some(target) = destination.and_then(|destination| destination.covered) else {
        return Ok(rt.clone());
    };
    let catalog = rt
        .stored()
        .workspace_catalog()
        .ok_or_else(|| refused("resident_scope_refused", "no registered workspace catalog"))?;
    let stored = catalog.open(&target)?;
    Run::open(stored.with_workspace_catalog(catalog.clone()))
}

/// Locate the registered workspace holding `run_id` as a
/// `resident_cycle_pipeline` run when `rt` does not hold it.
pub(in crate::app::resident) fn resident_cycle_home_target(
    rt: &Stored,
    run_id: &str,
) -> Option<FederatedWorkspaceTarget> {
    let catalog = rt.workspace_catalog()?;
    let store = rt.sqlite_store().ok()?;
    let current_ids = canonical_workspace_ids(rt.base()).ok()?;
    catalog
        .resolve_scope(&WorkspaceScope::AllRegistered)
        .ok()?
        .into_iter()
        .filter(|target| !current_ids.contains(&target.workspace_id))
        .find(|target| {
            orbit_runtime::JobRuns::shared(store.clone(), target.workspace_id.clone())
                .get_job_run(run_id)
                .ok()
                .flatten()
                .is_some_and(|run| run.job_id == RESIDENT_CYCLE_JOB)
        })
}

/// Canonical workspace IDs for this runtime (its partition ID plus, when
/// bound to a registered checkout, its logical catalog ID and partition
/// ID). Never includes checkout basenames or registered names.
pub(in crate::app::resident) fn canonical_workspace_ids(
    rt: &Base,
) -> Result<BTreeSet<String>, OrbitError> {
    let mut ids = BTreeSet::from([rt.workspace_id()?]);
    if let Some(binding) = rt.workspace_runtime_binding() {
        ids.insert(binding.logical_workspace_id.clone());
        ids.insert(binding.task_partition_id.clone());
    }
    Ok(ids)
}

#[cfg(unix)]
pub(crate) fn resident_workspace_is_local(rt: &Stored, selector: &str) -> bool {
    canonical_workspace_ids(rt.base())
        .and_then(|ids| Ok(!ids.is_disjoint(&resident_workspace_ids(rt, selector)?)))
        .unwrap_or_else(|error| {
            tracing::warn!(%error, selector, "could not resolve a resident call's workspace");
            false
        })
}

/// Canonical workspace IDs that `selector` resolves to: this runtime's
/// canonical IDs when `selector` names one of them, otherwise the
/// canonical workspace ID resolved by the catalog. Checkout directory
/// labels and registered names are never included as IDs, and unknown or
/// ambiguous selectors return an empty set. Unreadable IDs of this runtime are
/// an error: a scope check must not run without them.
pub(in crate::app::resident) fn resident_workspace_ids(
    rt: &Stored,
    selector: &str,
) -> Result<BTreeSet<String>, OrbitError> {
    let selector = selector.trim();
    if selector.is_empty() {
        return Ok(BTreeSet::new());
    }
    let own_ids = canonical_workspace_ids(rt.base())?;
    if own_ids.contains(selector) {
        return Ok(own_ids);
    }
    let mut ids = BTreeSet::new();
    if let Some(catalog) = rt.workspace_catalog()
        && let Ok(targets) =
            catalog.resolve_scope(&WorkspaceScope::Selectors(vec![selector.to_string()]))
        && targets.len() == 1
    {
        let target = &targets[0];
        if own_ids.contains(&target.workspace_id) {
            ids.extend(own_ids.iter().cloned());
        } else {
            ids.insert(target.workspace_id.clone());
        }
    }
    Ok(ids)
}

pub(in crate::app::resident) fn live_cycle_home_grant_local(
    rt: &Stored,
    run_id: &str,
) -> Option<(BTreeSet<String>, ResidentCycleGrant)> {
    let run = show_job_run_observed(rt, run_id).ok()?;
    if run.job_id != RESIDENT_CYCLE_JOB {
        return None;
    }
    // History reads recover interrupted task commits. Observational reads
    // fail closed when non-repairing inspection cannot verify that the home
    // partition is settled before reading the grant.
    task::inspect_live_execution_claims(rt).ok()?;
    let task_id = resident_cycle_mandate_of_run(rt, run_id).ok()?;
    let history = task::get_task_history(rt, &task_id).ok()?;
    let grant = live_run_grant(&history, run_id, Utc::now()).ok()??;
    Some((canonical_workspace_ids(rt.base()).ok()?, grant))
}

pub(crate) fn live_cycle_home_grant(
    rt: &Stored,
    run_id: &str,
) -> Option<(BTreeSet<String>, ResidentCycleGrant)> {
    let run_id = run_id.trim();
    if run_id.is_empty() {
        return None;
    }
    match show_job_run_observed(rt, run_id) {
        Ok(_) => live_cycle_home_grant_local(rt, run_id),
        Err(OrbitError::NotFound {
            kind: NotFoundKind::JobRun,
            ..
        }) => {
            let catalog = rt.workspace_catalog()?;
            let target = resident_cycle_home_target(rt, run_id)?;
            let foreign = catalog.open_observational(&target).ok()?;
            let (mut home_ids, grant) = live_cycle_home_grant_local(&foreign, run_id)?;
            home_ids.insert(target.workspace_id);
            Some((home_ids, grant))
        }
        Err(_) => None,
    }
}

pub(super) fn covered_workspaces_from_grant(
    rt: &Stored,
    home_ids: BTreeSet<String>,
    grant: &ResidentCycleGrant,
) -> Result<BTreeSet<String>, OrbitError> {
    let mut covered = home_ids;
    for selector in &grant.workspaces {
        covered.extend(resident_workspace_ids(rt, selector)?);
    }
    Ok(covered)
}

/// Whether the cycle's grant covers the current workspace: one of the
/// grant's workspace selectors resolves to a canonical ID of this runtime.
/// Unlike [`covered_workspaces_from_grant`], this does not add home IDs.
pub(in crate::app::resident) fn grant_covers_workspace(
    rt: &Stored,
    grant: &ResidentCycleGrant,
) -> Result<bool, OrbitError> {
    let covered = covered_workspaces_from_grant(rt, BTreeSet::new(), grant)?;
    Ok(!canonical_workspace_ids(rt.base())?.is_disjoint(&covered))
}

/// Whether `run_id` holds a mandate's live cycle in this workspace or
/// another workspace in the registered catalog.
pub(crate) fn is_live_resident_cycle_run(rt: &Stored, run_id: &str) -> bool {
    live_cycle_home_grant(rt, run_id).is_some()
}

/// Whether `run_id` is a live resident cycle allowed to read drain status
/// (`orbit.workflow.auto` action `status`), or with the `recover` right the
/// claim inspection (`orbit.drain.claims`), for the workspace `rt` and
/// `input` address. Returns `Ok(false)` when `run_id` is not a live cycle
/// so non-resident and stale callers fall through to operator capability.
pub(crate) fn resident_cycle_drain_status_allowed(
    rt: &Stored,
    run_id: &str,
    tool: &str,
    input: &Value,
) -> Result<bool, OrbitError> {
    let Some((home_ids, grant)) = live_cycle_home_grant(rt, run_id) else {
        return Ok(false);
    };
    let covered = covered_workspaces_from_grant(rt, home_ids, &grant)?;
    let current_ids = canonical_workspace_ids(rt.base())?;
    if current_ids.is_disjoint(&covered) {
        return Err(refused(
            "resident_scope_refused",
            format!(
                "workspace `{}` is outside the resident mandate's authority",
                rt.base().workspace_label()
            ),
        ));
    }
    ensure_named_workspaces_in_scope(rt, &covered, input)?;
    // The claim inspection names every in-flight attempt and its host; a
    // cycle reads it only to decide a claim recovery its grant allows.
    if is_drain_claims_read(tool) {
        require_right(&grant, tool, ResidentRight::Recover)?;
    }
    Ok(true)
}

/// The [`ResidentAttentionScope`] of `run_id`. `None` for any session that is
/// not the live cycle of a mandate: no run binding, another job's run, a stale
/// or expired cycle, a pending task commit, or a lookup that fails. The answer
/// widens no write: it only shapes what `orbit.attention` reads.
pub(crate) fn resident_cycle_attention_scope(
    rt: &Stored,
    run_id: Option<&str>,
) -> Option<ResidentAttentionScope> {
    let run_id = run_id.map(str::trim).filter(|id| !id.is_empty())?;
    let (home_ids, grant) = live_cycle_home_grant_local(rt, run_id)?;
    Some(ResidentAttentionScope {
        workspaces: covered_workspaces_from_grant(rt, home_ids, &grant)
            .inspect_err(|error| {
                tracing::warn!(
                    %error,
                    run_id,
                    "could not resolve a resident cycle's attention scope"
                );
            })
            .ok()?,
        reads_claims: grant.rights.contains(&ResidentRight::Recover),
    })
}

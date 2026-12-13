//! The resident cycle's tool boundary: what a cycle's agent may call, and
//! the action ledger that makes a recovery cycle skip what its dead
//! predecessor already did.
//!
//! A run scope naming a `resident_cycle_pipeline` run subjects its calls to
//! the cycle guard. Exercising a resident right on an operator-only operation
//! also requires the broker to authenticate that run. Reads always pass. Every
//! write needs the run to hold its mandate's live cycle and a recorded grant;
//! a right-gated write needs the right in that grant (observe-only grants
//! hold none), and any `workspace` the call names must be the assignment's
//! own workspace or one the grant covers. Moving a task to `done` also needs
//! its recorded pull requests closed: `orbit.workflow.land` is how a cycle lands
//! an open one. Moving a task held in review on its implementer's
//! unmet-criteria report to `done` waives those criteria: it needs the
//! `accept_shortfall` right and the call's acceptance of each held, partly
//! met criterion, judged under the task's write lock. Moving a task to
//! `archived` needs the `archive_superseded` right and no open pull request
//! bound to the task; the task's write lock judges the rest. Each admitted
//! write gets the next
//! `resident:<mandate>:<cycle>:<n>` key and a `started` row before it runs,
//! then one result row. In a recovery cycle, a call identical (tool and
//! canonical input) to one the dead cycle completed returns `already_done`
//! without running, and one the dead cycle left in doubt is refused.

use chrono::Utc;
use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_common::protocol::tool_input::optional_csv_or_string_list_alias;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{
    DecisionGate, NO_AUTO_APPROVE_TAG, NO_DRAIN_TAG, Task, TaskHistoryEntry, TaskStatus,
};
use orbit_types::workflow::{
    ConsensusList, RESIDENT_ACTION_EVENT, RESIDENT_CYCLE_JOB, ResidentActionConsensus,
    ResidentActionPhase, ResidentActionRow, ResidentCycleGrant, ResidentRight,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

use super::cycle::live_cycle_from_history;
use super::due::cycle_grant;
use super::shortfall::ACCEPT_SHORTFALL_FIELD;
use crate::app::task;
use crate::app::task::pilot::auto_approval_opted_out;
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::workspace::catalog::{FederatedWorkspaceTarget, WorkspaceScope};

std::thread_local! {
    /// The key of the most recent ledgered write on this thread that
    /// failed, was refused, or failed to close its ledger row. The broker
    /// dispatch on the same thread takes it to fill the envelope `action_key`
    /// (ORB-25284). The CLI also takes it for JSON errors; each dispatch clears
    /// stale keys first.
    static FAILED_RESIDENT_ACTION_KEY: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(feature = "test-support")]
thread_local! {
    static RESIDENT_ACTION_CLOSE_FAILURE: std::cell::RefCell<
        Option<Box<dyn FnOnce() -> OrbitError>>
    > =
        const { std::cell::RefCell::new(None) };
}

/// The checkpoint tool's name.
const RESIDENT_CHECKPOINT_TOOL: &str = "orbit.resident.checkpoint";

/// Friction update is the one resident write a cycle may also call through
/// another covered workspace's runtime on the same host.
const RESIDENT_FRICTION_UPDATE_TOOL: &str = "orbit.friction.update";

/// The refusal of a resident's move to `done` while the task's PR is open.
const RESIDENT_DONE_PR_OPEN: &str = "resident_done_pr_open";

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

/// The tool, operational input, and optional consensus envelope of one call.
#[derive(Clone, Copy)]
pub(super) struct ResidentCall<'a> {
    pub(super) tool: &'a str,
    pub(super) input: &'a Value,
    pub(super) consensus_input: Option<&'a Value>,
}

/// One admitted write's ledger entry.
pub(crate) struct ResidentActionTicket {
    ledger_runtime: Option<Box<Run>>,
    task_id: String,
    row: ResidentActionRow,
    update_grant: Option<Box<ResidentCycleGrant>>,
}

impl ResidentActionTicket {
    pub(super) fn new(
        ledger_runtime: Option<Box<Run>>,
        task_id: String,
        row: ResidentActionRow,
        update_grant: Option<Box<ResidentCycleGrant>>,
    ) -> Self {
        Self {
            ledger_runtime,
            task_id,
            row,
            update_grant,
        }
    }

    /// The cycle grant a task update was admitted under, for the audit
    /// under the task's write lock.
    pub(super) fn update_grant(&self) -> Option<&ResidentCycleGrant> {
        self.update_grant.as_deref()
    }

    pub(crate) fn resident_action_key(&self) -> &str {
        &self.row.key
    }

    /// The mandate task, when the call writes to the workspace its ledger
    /// is in; a cross-workspace call writes elsewhere.
    pub(crate) fn home_mandate(&self) -> Option<&str> {
        self.ledger_runtime
            .is_none()
            .then_some(self.task_id.as_str())
    }

    /// The mandate and cycle a call's key names, without that call's ordinal.
    /// Every same-cycle call shares it, so a retry sends the same mutation
    /// reason and replays its recorded receipt.
    pub(crate) fn cycle_scope(&self) -> String {
        format!("resident:{}:{}", self.task_id, self.row.cycle)
    }
}

impl std::fmt::Debug for ResidentActionTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResidentActionTicket")
            .field("cross_workspace", &self.ledger_runtime.is_some())
            .field("task_id", &self.task_id)
            .field("row", &self.row)
            .finish()
    }
}

/// Route a brokered write to the named, covered owner on this host.
/// Check the home grant before opening any other workspace.
pub(crate) fn resident_write_workspace(
    rt: &Run,
    run_id: &str,
    tool: &str,
    right: ResidentRight,
    input: &Value,
) -> Result<Run, OrbitError> {
    let Some(selector) = orbit_common::protocol::tool_input::optional_string(input, "workspace")?
    else {
        return Ok(rt.clone());
    };
    let (home_ids, grant) = live_cycle_home_grant_local(rt.stored(), run_id)
        .ok_or_else(|| refused("resident_cycle_stale", "no live resident cycle"))?;
    let in_home = !resident_workspace_ids(rt.stored(), &selector).is_disjoint(&home_ids);
    let allowed = covered_workspaces_from_grant(rt.stored(), home_ids, &grant);
    ensure_named_workspaces_in_scope(rt.stored(), &allowed, input)?;
    require_right(&grant, tool, right)?;
    if in_home {
        return Ok(rt.clone());
    }
    let catalog = rt
        .stored()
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
    let kernel = catalog.open(target)?;
    Ok(kernel.with_workspace_catalog(catalog.clone()).into_run())
}

/// Locate the registered workspace holding `run_id` as a
/// `resident_cycle_pipeline` run when `rt` does not hold it.
pub(super) fn resident_cycle_home_target(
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
pub(super) fn canonical_workspace_ids(rt: &Base) -> Result<BTreeSet<String>, OrbitError> {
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
        .is_ok_and(|ids| !ids.is_disjoint(&resident_workspace_ids(rt, selector)))
}

/// Canonical workspace IDs that `selector` resolves to: this runtime's
/// canonical IDs when `selector` names one of them, otherwise the
/// canonical workspace ID resolved by the catalog. Checkout directory
/// labels and registered names are never included as IDs, and unknown or
/// ambiguous selectors return an empty set.
pub(super) fn resident_workspace_ids(rt: &Stored, selector: &str) -> BTreeSet<String> {
    let selector = selector.trim();
    if selector.is_empty() {
        return BTreeSet::new();
    }
    let own_ids = canonical_workspace_ids(rt.base()).unwrap_or_default();
    if own_ids.contains(selector) {
        return own_ids;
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
    ids
}

pub(super) fn live_cycle_home_grant_local(
    rt: &Stored,
    run_id: &str,
) -> Option<(BTreeSet<String>, ResidentCycleGrant)> {
    let run = crate::app::run::show_job_run_observed(rt, run_id).ok()?;
    if run.job_id != RESIDENT_CYCLE_JOB {
        return None;
    }
    // History reads recover interrupted task commits. Observational reads
    // fail closed when non-repairing inspection cannot verify that the home
    // partition is settled before reading the grant.
    task::inspect_live_execution_claims(rt).ok()?;
    let task_id = crate::app::notice::resident_cycle_mandate_of_run(rt, run_id).ok()?;
    let history = task::get_task_history(rt, &task_id).ok()?;
    let grant = live_cycle_from_history(&history)
        .ok()?
        .filter(|live| live.run_id == run_id && live.expires_at > Utc::now())
        .and_then(|live| cycle_grant(&history, &live.cycle))?;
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
    match crate::app::run::show_job_run_observed(rt, run_id) {
        Ok(_) => live_cycle_home_grant_local(rt, run_id),
        Err(OrbitError::NotFound {
            kind: NotFoundKind::JobRun,
            ..
        }) => {
            let catalog = rt.workspace_catalog()?;
            let target = resident_cycle_home_target(rt, run_id)?;
            let foreign = catalog.open_observational(&target).ok()?.into_run();
            let (mut home_ids, grant) = live_cycle_home_grant_local(foreign.stored(), run_id)?;
            home_ids.insert(target.workspace_id);
            Some((home_ids, grant))
        }
        Err(_) => None,
    }
}

fn covered_workspaces_from_grant(
    rt: &Stored,
    home_ids: BTreeSet<String>,
    grant: &ResidentCycleGrant,
) -> BTreeSet<String> {
    let mut covered = home_ids;
    for selector in &grant.workspaces {
        covered.extend(resident_workspace_ids(rt, selector));
    }
    covered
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
    let covered = covered_workspaces_from_grant(rt, home_ids, &grant);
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
    if crate::runtime::authorization::is_drain_claims_read(tool) {
        require_right(&grant, tool, ResidentRight::Recover)?;
    }
    Ok(true)
}

/// The canonical workspace IDs a live resident cycle may read runtime
/// attention for: its mandate's own workspace and the ones its frozen
/// grant covers. `None` for any session that is not the live cycle of a
/// mandate: no run binding, another job's run, a stale or expired cycle,
/// a pending task commit, or a lookup that fails. The answer widens no
/// write: it only lets `orbit.attention` read the runtime kinds for these
/// workspaces.
pub(crate) fn resident_cycle_attention_scope(
    rt: &Stored,
    run_id: Option<&str>,
) -> Option<BTreeSet<String>> {
    let run_id = run_id.map(str::trim).filter(|id| !id.is_empty())?;
    let (home_ids, grant) = live_cycle_home_grant_local(rt, run_id)?;
    Some(covered_workspaces_from_grant(rt, home_ids, &grant))
}

/// Admit the call before dispatch. Only the authenticated resident broker may
/// substitute a cycle's grant for operator authority.
pub(crate) fn admit_resident_cycle_call(
    rt: &Run,
    run_id: Option<&str>,
    brokered_resident: bool,
    tool: &str,
    class: ResidentCallClass,
    input: &Value,
    consensus_input: Option<&Value>,
) -> Result<ResidentCallAdmission, OrbitError> {
    let right_gated = crate::runtime::authorization::is_resident_cycle_right_gated_operation(tool);
    // The registry's pipeline invoke gate already requires a host-authorized
    // child admission for every non-brokered managed caller. An auto-task write
    // is held to a resident cycle's grant by `check_resident_cycle_grant` alone,
    // so an ordinary managed run keeps the auto-task authority it had before.
    let cycle_scoped_auto_task = matches!(tool, "orbit.auto_task.add" | "orbit.auto_task.update");
    if right_gated
        && run_id.is_some()
        && !brokered_resident
        && tool != "orbit.pipeline.invoke"
        && !cycle_scoped_auto_task
    {
        return Err(OrbitError::CapabilityDenied(format!(
            "a managed run may call '{tool}' only through its resident cycle's broker"
        )));
    }
    let admission = check_resident_cycle_grant(
        rt,
        run_id,
        brokered_resident,
        class,
        ResidentCall {
            tool,
            input,
            consensus_input,
        },
    )?;
    if right_gated && brokered_resident && matches!(admission, ResidentCallAdmission::Proceed) {
        return Err(OrbitError::CapabilityDenied(format!(
            "the resident cycle did not admit '{tool}'"
        )));
    }
    Ok(admission)
}

fn check_resident_cycle_grant(
    rt: &Run,
    run_id: Option<&str>,
    brokered_resident: bool,
    class: ResidentCallClass,
    call: ResidentCall<'_>,
) -> Result<ResidentCallAdmission, OrbitError> {
    let tool = call.tool;
    let Some(run_id) = run_id.map(str::trim).filter(|id| !id.is_empty()) else {
        return Ok(ResidentCallAdmission::Proceed);
    };
    let run = match crate::app::run::show_job_run_observed(rt.stored(), run_id) {
        Ok(run) => run,
        Err(error) => {
            // Only a run that does not exist is not a resident cycle.
            // Any other lookup failure leaves the call unverified, so
            // a write fails closed instead of bypassing the guard.
            if matches!(
                error,
                OrbitError::NotFound {
                    kind: NotFoundKind::JobRun,
                    ..
                }
            ) {
                if class == ResidentCallClass::Read {
                    return Ok(ResidentCallAdmission::Proceed);
                }
                let Some(target) = resident_cycle_home_target(rt.stored(), run_id) else {
                    return Ok(ResidentCallAdmission::Proceed);
                };
                if tool != RESIDENT_FRICTION_UPDATE_TOOL
                    && (!brokered_resident
                        || crate::runtime::authorization::resident_workspace_write_right(tool)
                            .is_none())
                {
                    return Err(refused(
                        "resident_scope_refused",
                        "a resident cycle writes only through its mandate's own workspace",
                    ));
                }
                let mut home = rt
                    .stored()
                    .workspace_catalog()
                    .ok_or_else(|| {
                        refused(
                            "resident_lookup_refused",
                            format!("missing workspace catalog for resident cycle run `{run_id}`"),
                        )
                    })?
                    .open(&target)
                    .map_err(|error| {
                        refused(
                            "resident_lookup_refused",
                            format!("could not verify the resident cycle run `{run_id}`: {error}"),
                        )
                    })?;
                if home.stored().workspace_catalog().is_none()
                    && let Some(catalog) = rt.stored().workspace_catalog()
                {
                    home = home.with_workspace_catalog(catalog.clone());
                }
                let home = home.into_run();
                return check_resident_cycle_grant_for(&home, rt, run_id, class, call, true);
            }
            if class == ResidentCallClass::Read {
                return Ok(ResidentCallAdmission::Proceed);
            }
            return Err(refused(
                "resident_lookup_refused",
                format!("could not verify the resident cycle run `{run_id}`: {error}"),
            ));
        }
    };
    if run.job_id != RESIDENT_CYCLE_JOB || class == ResidentCallClass::Read {
        return Ok(ResidentCallAdmission::Proceed);
    }
    if !brokered_resident
        && matches!(
            class,
            ResidentCallClass::Gated(
                ResidentRight::Jobs | ResidentRight::Config | ResidentRight::AutoTask
            )
        )
    {
        return Err(OrbitError::CapabilityDenied(format!(
            "a resident cycle may call '{tool}' only through its broker"
        )));
    }
    check_resident_cycle_grant_for(rt, rt, run_id, class, call, false)
}

fn check_resident_cycle_grant_for(
    rt: &Run,
    target: &Run,
    run_id: &str,
    class: ResidentCallClass,
    call: ResidentCall<'_>,
    cross_workspace: bool,
) -> Result<ResidentCallAdmission, OrbitError> {
    let ResidentCall { tool, input, .. } = call;
    let task_id = crate::app::notice::resident_cycle_mandate_of_run(rt.stored(), run_id)?;
    let history = task::get_task_history(rt.stored(), &task_id)?;
    let grant = live_cycle_from_history(&history)?
        .filter(|live| live.run_id == run_id && live.expires_at > Utc::now())
        .and_then(|live| cycle_grant(&history, &live.cycle))
        .ok_or_else(|| {
            refused(
                "resident_cycle_stale",
                "this run holds no live resident cycle; it may only read",
            )
        })?;
    let allowed =
        covered_workspaces_from_grant(rt.stored(), canonical_workspace_ids(rt.base())?, &grant);
    if cross_workspace {
        let target_ids = canonical_workspace_ids(target.base())?;
        if target_ids.is_disjoint(&allowed) {
            let target_label = target.base().workspace_label();
            return Err(refused(
                "resident_scope_refused",
                format!("workspace `{target_label}` is outside the resident mandate's authority"),
            ));
        }
    }
    ensure_named_workspaces_in_scope(rt.stored(), &allowed, input)?;
    // A grant is frozen at admission, but the deadline remains effective
    // during a live cycle, including when it is subsequently shortened.
    if matches!(
        class,
        ResidentCallClass::Gated(_)
            | ResidentCallClass::PromoteTask
            | ResidentCallClass::CompleteTask
            | ResidentCallClass::ArchiveTask
    ) {
        let mandate = super::resident_mandate_from_artifact(rt, &task_id)?
            .map_err(OrbitError::InvalidInput)?;
        if mandate
            .deadline
            .is_some_and(|deadline| deadline <= Utc::now())
        {
            return Err(refused(
                "resident_right_refused",
                format!("`{tool}` is unavailable after the mandate deadline"),
            ));
        }
    }
    let reader_answer =
        tool == DecisionVerb::Answer.tool_name() && super::reader::is_reader_answer(input);
    let consensus_raise = tool == DecisionVerb::Raise.tool_name()
        && optional_csv_or_string_list_alias(input, &["gate"])?.is_some_and(|gates| {
            gates
                .iter()
                .any(|gate| gate == DecisionGate::ConsensusDecision.as_str())
        });
    if consensus_raise && (grant.observe_only || cross_workspace) {
        return Err(refused(
            "consensus_decision_refused",
            "a consensus decision is raised through an active home cycle",
        ));
    }
    if reader_answer && (grant.observe_only || cross_workspace) {
        return Err(refused(
            "consensus_reader_refused",
            "a reader answers through its active home cycle",
        ));
    }
    match class {
        ResidentCallClass::Read | ResidentCallClass::Open => {}
        ResidentCallClass::Gated(ResidentRight::AnswerTriage) if reader_answer => {}
        ResidentCallClass::Handoff => {
            return Err(refused(
                "resident_handoff_by_checkpoint",
                format!(
                    "a cycle does not move tasks to review; checkpoint with outcome `handoff` and finalize moves assignment {task_id}"
                ),
            ));
        }
        ResidentCallClass::Gated(right) => {
            require_right(&grant, tool, right)?;
            if right == ResidentRight::Jobs {
                crate::app::run::validate_resident_job_call(target.host(), tool, input)?;
            }
            if right == ResidentRight::Config {
                super::ResidentConfigCalls(target.base()).validate(input)?;
            }
        }
        ResidentCallClass::PromoteTask => {
            let has_promote = grant.rights.contains(&ResidentRight::Promote);
            let has_promote_held = grant.rights.contains(&ResidentRight::PromoteHeld);
            if !has_promote && !has_promote_held {
                require_right(&grant, tool, ResidentRight::Promote)?;
            } else if !(has_promote && has_promote_held)
                && let Some(id) = subject_of(input)
                && let Ok(target) = task::get_task(rt.stored(), &id)
            {
                let held =
                    target.status == TaskStatus::Proposed && auto_approval_opted_out(&target.tags);
                if held {
                    require_right(&grant, tool, ResidentRight::PromoteHeld)?;
                } else {
                    require_right(&grant, tool, ResidentRight::Promote)?;
                }
            }
        }
        ResidentCallClass::CompleteTask => {
            // The task write's locked audit judges the hold, the landing and
            // each acceptance; this refuses a call its grant cannot make.
            let accepts = input
                .get(ACCEPT_SHORTFALL_FIELD)
                .is_some_and(|value| !value.is_null());
            let right = if accepts {
                ResidentRight::AcceptShortfall
            } else {
                ResidentRight::Merge
            };
            require_right(&grant, tool, right)?;
            refuse_done_with_open_pull_request(rt.host(), input)?;
        }
        ResidentCallClass::ArchiveTask => {
            // The task write's locked audit judges the task and the evidence.
            require_right(&grant, tool, ResidentRight::ArchiveSuperseded)?;
            super::archive::refuse_archive_with_open_pull_request(rt.host(), input)?;
        }
        ResidentCallClass::Refused => {
            return Err(refused(
                "resident_tool_refused",
                format!("a resident cycle may not call `{tool}`"),
            ));
        }
    }
    // Classify after rights checks: a call the mandate's rights do not cover
    // gets the rights refusal, never a hold. A decision answer is classified
    // with its request's gate, which the floor reads.
    let mut derived = Vec::new();
    if tool == DecisionVerb::Answer.tool_name()
        && let Some(note) = input.get("note").and_then(Value::as_str)
    {
        super::BlindSeats(rt.host()).check_text([("note", note)])?;
    }
    if reader_answer {
        derived.push((
            "gate",
            super::ConsensusReader(rt)
                .request_gate(input["id"].as_str().unwrap_or_default())?
                .as_str()
                .to_string(),
        ));
    } else if tool == DecisionVerb::Answer.tool_name()
        && let Some(id) = input
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        && let Ok(Some(request)) = task::get_decision_request(rt, id)
    {
        derived.push(("gate", request.gate.as_str().to_string()));
    }
    let consensus = super::classify::classify_resident_write(
        rt.base().consensus_settings(),
        tool,
        input,
        &derived,
    );
    if reader_answer
        && consensus
            .as_ref()
            .is_some_and(|classified| classified.list != ConsensusList::NoApproval)
    {
        return Err(refused(
            "consensus_reader_refused",
            "policy requires approval for this decision answer",
        ));
    }
    if !reader_answer
        && tool != RESIDENT_CHECKPOINT_TOOL
        && let Some(ref classified) = consensus
        && classified.list != ConsensusList::NoApproval
    {
        return super::consensus_hold::ConsensusHold(rt).admit_held_call(
            &task_id,
            &grant,
            call,
            super::consensus_hold::ConsensusHold(target),
            cross_workspace,
            classified.clone(),
        );
    }
    open_resident_action(
        rt,
        &task_id,
        &grant,
        call,
        &history,
        cross_workspace,
        consensus,
    )
}

/// Check the resident's approval authority on the same locked snapshot
/// the update will write. Return the audit text for a held approval, whose
/// pilot assessment `assess_held` certifies under the same lock.
pub(super) fn resident_task_update_audit(
    ticket: &ResidentActionTicket,
    task: &Task,
    status: Option<TaskStatus>,
    tags: Option<&[String]>,
    assess_held: &dyn Fn(&Task) -> Result<String, OrbitError>,
) -> Result<Option<String>, OrbitError> {
    let grant = ticket.update_grant.as_deref().ok_or_else(|| {
        OrbitError::Execution("resident task update is missing its admission grant".into())
    })?;
    let approval_tags = [NO_AUTO_APPROVE_TAG, NO_DRAIN_TAG];
    let held = task.status == TaskStatus::Proposed && auto_approval_opted_out(&task.tags);
    if held
        && (status == Some(TaskStatus::InProgress)
            || tags.is_some_and(|tags| {
                approval_tags.iter().any(|tag| {
                    task.tags.iter().any(|stored| stored == tag)
                        && !tags.iter().any(|requested| requested.trim() == *tag)
                })
            }))
    {
        return Err(refused(
            "resident_held_promotion_refused",
            "a held proposal requires approval before starting and keeps its approval opt-out",
        ));
    }
    if status != Some(TaskStatus::Backlog) {
        return Ok(None);
    }
    let tool = TaskVerb::Update.tool_name();
    if !held {
        require_right(grant, tool, ResidentRight::Promote)?;
        return Ok(None);
    }
    require_right(grant, tool, ResidentRight::PromoteHeld)?;
    let assessment = assess_held(task)?;
    Ok(Some(format!(
        "Approved after task-pilot assessment {assessment} using the `promote_held` grant for resident action {}.",
        ticket.row.key,
    )))
}

/// A task whose delivery has not landed is not done: refuse the move while
/// a pull request recorded for it is open. A forge that cannot answer
/// refuses too. An unknown task is the update's own error to report.
fn refuse_done_with_open_pull_request(rt: &Host, input: &Value) -> Result<(), OrbitError> {
    let Some(id) = subject_of(input) else {
        return Ok(());
    };
    let task = match task::get_task(rt.stored(), &id) {
        Ok(task) => task,
        Err(OrbitError::NotFound { .. }) => return Ok(()),
        Err(error) => return Err(error),
    };
    let open = crate::app::task::open_recorded_pull_requests(rt, &task).map_err(|error| {
        refused(
            "resident_lookup_refused",
            format!("could not verify that task `{id}` has no open pull request: {error}"),
        )
    })?;
    match open.as_slice() {
        [] => Ok(()),
        open => Err(refused(
            RESIDENT_DONE_PR_OPEN,
            format!(
                "task `{id}` still has open pull requests {open:?}; land it with \
                     `orbit.workflow` action `land` instead of marking it done"
            ),
        )),
    }
}

fn ensure_named_workspaces_in_scope(
    rt: &Stored,
    allowed: &BTreeSet<String>,
    input: &Value,
) -> Result<(), OrbitError> {
    for selector in named_workspaces(input) {
        let resolved = resident_workspace_ids(rt, &selector);
        if resolved.is_empty() || resolved.is_disjoint(allowed) {
            return Err(refused(
                "resident_scope_refused",
                format!("workspace `{selector}` is outside the resident mandate's authority"),
            ));
        }
    }
    Ok(())
}

/// Key and record a write before it runs, or answer it from the dead
/// cycle's ledger.
fn open_resident_action(
    rt: &Run,
    task_id: &str,
    grant: &ResidentCycleGrant,
    call: ResidentCall<'_>,
    history: &[TaskHistoryEntry],
    cross_workspace: bool,
    consensus: Option<ResidentActionConsensus>,
) -> Result<ResidentCallAdmission, OrbitError> {
    let ResidentCall { tool, input, .. } = call;
    let digest = input_digest(tool, input);
    if let Some(dead) = grant.recovery_of.as_deref() {
        let legacy_digest = legacy_input_digest(tool, input);
        let matches_row = |row: &ResidentActionRow| {
            row.input_digest == digest || row.input_digest == legacy_digest
        };
        let prior = action_rows(history, dead);
        if let Some(done) = prior.iter().find(|row| {
            matches_row(row)
                && matches!(
                    row.phase,
                    ResidentActionPhase::Ok | ResidentActionPhase::AlreadyDone
                )
        }) {
            return Ok(ResidentCallAdmission::AlreadyDone(json!({
                "resident_action": "already_done",
                "key": done.key,
                "ref": done.reference,
                "subject": done.subject,
            })));
        }
        if let Some(doubt) = prior
            .iter()
            .find(|row| matches_row(row) && row.phase == ResidentActionPhase::Started)
        {
            return Err(refused(
                "resident_action_in_doubt",
                format!(
                    "the dead cycle started this call as `{}` and never reported it; check its effect instead of repeating it",
                    doubt.key
                ),
            ));
        }
        // A legacy row stores only the old order-sensitive digest, so a
        // non-matching call to the same tool cannot be told apart from a
        // reordered repeat of that row. Refuse rather than replay a
        // completed or in-doubt legacy mutation.
        if let Some(legacy) = prior.iter().find(|row| {
            is_legacy_digest(&row.input_digest)
                && row.tool == tool
                && matches!(
                    row.phase,
                    ResidentActionPhase::Ok
                        | ResidentActionPhase::AlreadyDone
                        | ResidentActionPhase::Started
                )
        }) {
            return Err(refused(
                "resident_action_in_doubt",
                format!(
                    "the dead cycle recorded this tool as `{}` under a legacy input digest; its effect cannot be matched to this call, so check its effect instead of repeating it",
                    legacy.key
                ),
            ));
        }
    }
    // The checkpoint is the cycle's record of its actions, not one of them.
    if tool == RESIDENT_CHECKPOINT_TOOL {
        return Ok(ResidentCallAdmission::Proceed);
    }
    refuse_scalar_field_projection(tool, input)?;
    let mut row = ResidentActionRow {
        key: String::new(),
        cycle: grant.cycle.clone(),
        tool: tool.to_string(),
        input_digest: digest,
        subject: subject_of(input),
        phase: ResidentActionPhase::Started,
        reference: None,
        consensus,
    };
    // Number under the assignment lock so concurrent calls get distinct keys.
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(task_id, &mut || {
            let rows = action_rows(&task::get_task_history(rt.stored(), task_id)?, &grant.cycle);
            if tool == TaskVerb::ResumeDelivery.tool_name()
                && rows.iter().any(|row| row.tool == tool)
            {
                return Err(refused(
                    "resident_recovery_limit",
                    "this cycle already attempted delivery recovery",
                ));
            }
            let next = rows.len() + 1;
            row.key = format!("resident:{task_id}:{}:{next}", grant.cycle);
            append_resident_action_row(rt.stored(), task_id, &row)
        })?;
    Ok(ResidentCallAdmission::Ledgered(ResidentActionTicket {
        ledger_runtime: cross_workspace.then(|| Box::new(rt.clone())),
        task_id: task_id.to_string(),
        row,
        update_grant: (tool == TaskVerb::Update.tool_name()).then(|| Box::new(grant.clone())),
    }))
}

pub(super) fn append_resident_action_row(
    rt: &Stored,
    task_id: &str,
    row: &ResidentActionRow,
) -> Result<(), OrbitError> {
    let note = serde_json::to_string(row)
        .map_err(|error| OrbitError::Execution(format!("serialize action row: {error}")))?;
    super::step::append_resident_history(rt, task_id, RESIDENT_ACTION_EVENT, note)
}

/// Record how a ledgered write ended. The key travels back in the
/// response (or RemoteTool error detail) so the cycle can cite it in its
/// checkpoint. Other error variants — and a failed terminal ledger write —
/// stash their key for the broker or CLI JSON error `action_key`.
pub(crate) fn close_resident_action(
    rt: &Run,
    ticket: ResidentActionTicket,
    result: &mut Result<Value, OrbitError>,
) -> Result<(), OrbitError> {
    let ResidentActionTicket {
        ledger_runtime,
        task_id,
        mut row,
        ..
    } = ticket;
    row.phase = match result {
        Ok(_) => ResidentActionPhase::Ok,
        Err(OrbitError::PolicyDenied(_)) => ResidentActionPhase::Refused,
        Err(_) => ResidentActionPhase::Failed,
    };
    if let Ok(value) = result {
        row.reference = ["run_id", "id", "task_id"]
            .into_iter()
            .find_map(|key| {
                value
                    .get(key)
                    .or_else(|| value.get("task").and_then(|task| task.get(key)))
                    .and_then(Value::as_str)
            })
            .map(str::to_string);
        if let Value::Object(map) = value {
            map.insert("resident_action_key".into(), json!(row.key));
        }
    }
    if let Err(OrbitError::RemoteTool { payload, .. }) = result {
        // Keep remote diagnostics, including non-object detail, while
        // reserving the action key for this local ledger's admission.
        if !payload.is_object() {
            *payload = json!({"detail": payload.take()});
        }
        let detail = &mut payload["detail"];
        if !detail.is_object() {
            *detail = match detail.take() {
                Value::Null => json!({}),
                remote_detail => json!({"remote_detail": remote_detail}),
            };
        }
        detail["resident_action_key"] = json!(row.key);
    }
    let ledger = ledger_runtime.as_deref().unwrap_or(rt);
    let outcome = {
        #[cfg(feature = "test-support")]
        {
            if let Some(error) = take_resident_action_close_failure() {
                Err(error)
            } else {
                append_resident_action_row(ledger.stored(), &task_id, &row)
            }
        }
        #[cfg(not(feature = "test-support"))]
        {
            append_resident_action_row(ledger.stored(), &task_id, &row)
        }
    };
    if result.is_err() || outcome.is_err() {
        record_failed_resident_action_key(&row.key);
    }
    outcome
}

/// Run `operation` with the next terminal resident-action ledger write on this
/// thread failing with `fail()`, after admission and the tool handler succeed.
#[cfg(feature = "test-support")]
pub fn with_resident_action_close_failure<T>(
    fail: impl FnOnce() -> OrbitError + 'static,
    operation: impl FnOnce() -> T,
) -> T {
    struct Restore(Option<Box<dyn FnOnce() -> OrbitError>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            RESIDENT_ACTION_CLOSE_FAILURE.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let previous =
        RESIDENT_ACTION_CLOSE_FAILURE.with(|slot| slot.borrow_mut().replace(Box::new(fail)));
    let _restore = Restore(previous);
    operation()
}

#[cfg(feature = "test-support")]
fn take_resident_action_close_failure() -> Option<OrbitError> {
    RESIDENT_ACTION_CLOSE_FAILURE
        .with(|slot| slot.borrow_mut().take())
        .map(|fail| fail())
}

/// Drop any stale ledger key left on this thread.
pub(crate) fn clear_failed_resident_action_key() {
    FAILED_RESIDENT_ACTION_KEY.with(|slot| *slot.borrow_mut() = None);
}

/// Take the ledger key a ledgered write on this thread failed with.
pub fn take_failed_resident_action_key() -> Option<String> {
    FAILED_RESIDENT_ACTION_KEY.with(|slot| slot.borrow_mut().take())
}

fn record_failed_resident_action_key(key: &str) {
    FAILED_RESIDENT_ACTION_KEY.with(|slot| *slot.borrow_mut() = Some(key.to_string()));
}

/// Every action row recorded under `cycle`, latest state per key, in key order.
pub(crate) fn action_rows(history: &[TaskHistoryEntry], cycle: &str) -> Vec<ResidentActionRow> {
    let mut rows: Vec<ResidentActionRow> = Vec::new();
    for row in history
        .iter()
        .filter(|entry| entry.event == RESIDENT_ACTION_EVENT)
        .filter_map(|entry| serde_json::from_str::<ResidentActionRow>(entry.note.as_deref()?).ok())
        .filter(|row| row.cycle == cycle)
    {
        match rows.iter_mut().find(|existing| existing.key == row.key) {
            Some(existing) => *existing = row,
            None => rows.push(row),
        }
    }
    rows
}

fn digest_of(bytes: &[u8]) -> String {
    orbit_types::identity::lower_hex(Sha256::digest(bytes))
}

/// `sha256:v2:` over the call's canonical input (object keys sorted
/// recursively, array order preserved).
pub(super) fn input_digest(tool: &str, input: &Value) -> String {
    orbit_common::protocol::canonical_call_digest(tool, input)
}

/// Pre-canonicalisation digest (`sha256:<hex>` over the input as
/// serialised). Only used to recognise byte-identical legacy rows.
// compat-until: 2026-12-08 (ceddcf70d0b1, ORB-23262)
fn legacy_input_digest(tool: &str, input: &Value) -> String {
    let bytes = serde_json::to_vec(&json!([tool, input])).unwrap_or_default();
    format!("sha256:{}", digest_of(&bytes))
}

fn is_legacy_digest(digest: &str) -> bool {
    digest.starts_with("sha256:") && !digest.starts_with("sha256:v2:")
}

/// A `field` projection of one field answers that field's bare value, which
/// has no object to carry the `resident_action_key` a cycle cites. Refuse it
/// before the ledger opens, so the write never runs unrecorded. A `fields`
/// list, or a `field` naming several fields, answers an object and keeps it.
pub(super) fn refuse_scalar_field_projection(tool: &str, input: &Value) -> Result<(), OrbitError> {
    if input.get("fields").is_some() {
        return Ok(());
    }
    let projection = optional_csv_or_string_list_alias(input, &["fields", "field"])?;
    if projection.is_some_and(|fields| fields.len() == 1) {
        return Err(refused(
            "resident_projection_refused",
            format!(
                "`{tool}` with a `field` projection answers a bare value, which carries \
                 no `resident_action_key`; request the field in a `fields` list instead"
            ),
        ));
    }
    Ok(())
}

pub(super) fn subject_of(input: &Value) -> Option<String> {
    ["id", "task_id", "run_id", "job_name"]
        .into_iter()
        .find_map(|key| input.get(key).and_then(Value::as_str))
        .map(str::to_string)
}

/// The workspaces a call's input names.
fn named_workspaces(input: &Value) -> Vec<String> {
    let mut named = Vec::new();
    for key in ["workspace", "workspaces"] {
        match input.get(key) {
            Some(Value::String(value)) if !value.trim().is_empty() => {
                named.push(value.trim().to_string());
            }
            Some(Value::Array(values)) => named.extend(
                values
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string),
            ),
            _ => {}
        }
    }
    named
}

pub(super) fn refused(code: &str, detail: impl std::fmt::Display) -> OrbitError {
    OrbitError::PolicyDenied(format!("{code}: {detail}"))
}

/// Refuse a right-gated write the grant does not hold the right for.
pub(super) fn require_right(
    grant: &ResidentCycleGrant,
    tool: &str,
    right: ResidentRight,
) -> Result<(), OrbitError> {
    if grant.rights.contains(&right) {
        return Ok(());
    }
    let why = grant
        .narrowed_by
        .as_deref()
        .map(|cause| format!(" (observe-only: {cause})"))
        .unwrap_or_default();
    Err(refused(
        "resident_right_refused",
        format!("`{tool}` needs the `{}` right{why}", right.as_str()),
    ))
}

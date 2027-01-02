use orbit_common::OrbitError;
use orbit_store::contract::{TaskDecisionSnapshot, TaskListFilter};
use orbit_types::task::{
    DecisionGate, DecisionHistoryProjection, DecisionRequest, DecisionRequestState, TaskStatus,
};
use serde_json::json;

use crate::app::task;
use crate::app::task::decision::query::{
    PilotEvidencePolicy, TaskDecisionRead, get_task_decision_requests_for_scan,
};
use crate::app::task::task_bundle_scan_result;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

/// Decision requests readable in a workspace scan, with tasks that could not
/// be read identified separately so a partial result never looks complete.
#[derive(Debug, Default)]
pub struct DecisionRequestListing {
    /// Matching requests, oldest first.
    pub requests: Vec<DecisionRequest>,
    /// Per-task bundle corruption and unreadable pilot evidence encountered
    /// during the scan.
    pub warnings: Vec<String>,
}

/// One task's decision requests as a workspace scan reads them.
pub(crate) enum TaskDecisionRecheck {
    /// Every request on the task, in any state.
    Read(Vec<DecisionRequest>),
    /// A scan leaves the task out; the warning names it and the cause.
    Unreadable(String),
}

/// The tasks a workspace scan reads.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ScanPopulation {
    /// Every registered task, so a corrupt finished bundle still warns.
    Registered,
    /// Tasks in a non-terminal status only, at no cost per finished task.
    Open,
}

/// Which requests a workspace scan reads, and how.
#[derive(Clone, Copy)]
pub(super) struct DecisionScan {
    pub(super) include_closed: bool,
    /// Leave out and report a task with a corrupt bundle or unreadable
    /// pilot evidence instead of failing the scan.
    pub(super) tolerate_unreadable: bool,
    /// Which tasks a scan without a `task_id` reads.
    pub(super) population: ScanPopulation,
    /// Derive evidence-dependent answers of open requests. A scan without
    /// them reads local records only, with no Git or forge read. It records
    /// the snapshot of a task whose requests are all closed, which reads the
    /// same either way.
    pub(super) derive: bool,
}

/// One scanned request with its history projection.
pub(super) struct ScannedDecision {
    pub(super) request: DecisionRequest,
    pub(super) history: DecisionHistoryProjection,
}

#[derive(Default)]
pub(super) struct ScannedDecisions {
    pub(super) requests: Vec<ScannedDecision>,
    pub(super) warnings: Vec<String>,
}

impl ScannedDecisions {
    fn into_listing(self) -> DecisionRequestListing {
        DecisionRequestListing {
            requests: self
                .requests
                .into_iter()
                .map(|scanned| scanned.request)
                .collect(),
            warnings: self.warnings,
        }
    }
}

/// Read one task's requests from local records under the isolation a
/// workspace scan applies: a corrupt bundle or unreadable pilot evidence is
/// reported, and every other error still fails.
pub(crate) fn recheck_task_decision_requests(
    rt: &Run,
    task_id: &str,
) -> Result<TaskDecisionRecheck, OrbitError> {
    let mut warnings = Vec::new();
    let read = get_task_decision_requests_for_scan(
        rt,
        task_id,
        false,
        PilotEvidencePolicy::IsolateUnreadable,
    );
    let read = classify_damaged_bundle(rt.stored(), task_id, read);
    let Some(TaskDecisionRead { projected, .. }) = task_bundle_scan_result(read, &mut warnings)?
    else {
        return Ok(TaskDecisionRecheck::Unreadable(warnings.concat()));
    };
    Ok(match projected.unreadable_pilot_evidence {
        Some(cause) => {
            TaskDecisionRecheck::Unreadable(unreadable_pilot_evidence_warning(task_id, &cause))
        }
        None => TaskDecisionRecheck::Read(projected.requests),
    })
}

/// Decision requests across the workspace, oldest first. Open requests
/// only unless `include_closed`; `gate` and `task_id` narrow the list.
/// Strict: any unreadable bundle or pilot evidence fails the call. Listing
/// surfaces use [`list_decision_requests_with_warnings`] for partial results.
pub fn list_decision_requests(
    rt: &Run,
    gate: Option<DecisionGate>,
    task_id: Option<&str>,
    include_closed: bool,
) -> Result<Vec<DecisionRequest>, OrbitError> {
    Ok(scan_decision_requests(rt, gate, task_id, include_closed, false)?.requests)
}

/// List readable requests and warn for corrupt bundles and unreadable pilot
/// evidence in a workspace scan. An explicit `task_id` stays strict, as do
/// other errors.
pub fn list_decision_requests_with_warnings(
    rt: &Run,
    gate: Option<DecisionGate>,
    task_id: Option<&str>,
    include_closed: bool,
) -> Result<DecisionRequestListing, OrbitError> {
    scan_decision_requests(rt, gate, task_id, include_closed, task_id.is_none())
}

/// [`list_decision_requests_with_warnings`] for the open requests of open
/// tasks, which is all a scheduler pass acts on. A finished task is neither
/// read nor warned about.
pub(crate) fn list_open_task_decision_requests(
    rt: &Run,
) -> Result<DecisionRequestListing, OrbitError> {
    let scan = DecisionScan {
        include_closed: false,
        tolerate_unreadable: true,
        population: ScanPopulation::Open,
        derive: true,
    };
    Ok(scan_decision_projections(rt, &[], None, scan)?.into_listing())
}

/// Open act requests on open holder tasks: the only acts an owner withdrawal
/// can act on, since a finished holder's binding is never current. Finished
/// tasks cost no read, and local records only.
pub(in crate::app::task::decision) fn list_open_task_act_requests(
    rt: &Run,
) -> Result<DecisionRequestListing, OrbitError> {
    let scan = DecisionScan {
        include_closed: false,
        tolerate_unreadable: true,
        population: ScanPopulation::Open,
        derive: false,
    };
    Ok(scan_decision_projections(rt, &[DecisionGate::ActRequest], None, scan)?.into_listing())
}

/// Open agent-raised requests (`agent_request` and `act_request`) across
/// readable tasks in the workspace, tolerating unrelated corrupt bundles or
/// unreadable pilot evidence and reading local records only.
pub(in crate::app::task::decision) fn list_open_agent_decision_requests(
    rt: &Run,
) -> Result<DecisionRequestListing, OrbitError> {
    let scan = DecisionScan {
        include_closed: false,
        tolerate_unreadable: true,
        population: ScanPopulation::Registered,
        derive: false,
    };
    Ok(scan_decision_projections(
        rt,
        &[DecisionGate::AgentRequest, DecisionGate::ActRequest],
        None,
        scan,
    )?
    .into_listing())
}

/// Projection inputs outside the bundle. A different tool registry or
/// native platform must not reuse a pilot
/// request's closed state from another runtime. Bump the version when
/// changing decision folding semantics across binary versions.
pub(crate) fn decision_projection_key(rt: &Host) -> String {
    let mut tools = rt.allowlist_known_tool_names();
    tools.sort();
    orbit_common::security::release::sha256_hex(
        json!(["decision-projection-v8", std::env::consts::OS, tools])
            .to_string()
            .as_bytes(),
    )
}

pub(crate) fn record_decision_snapshots(rt: &Stored, records: &[TaskDecisionSnapshot]) {
    if !records.is_empty()
        && let Err(error) = rt.stores().tasks().record_task_decision_snapshots(records)
    {
        tracing::debug!(%error, "decision snapshots not recorded");
    }
}

fn scan_decision_requests(
    rt: &Run,
    gate: Option<DecisionGate>,
    task_id: Option<&str>,
    include_closed: bool,
    tolerate_unreadable: bool,
) -> Result<DecisionRequestListing, OrbitError> {
    let gates: Vec<DecisionGate> = gate.into_iter().collect();
    let scanned = scan_decision_projections(
        rt,
        &gates,
        task_id,
        DecisionScan {
            include_closed,
            tolerate_unreadable,
            population: ScanPopulation::Registered,
            derive: true,
        },
    )?;
    Ok(scanned.into_listing())
}

/// Requests in the scope with their history projections, oldest first.
/// An empty `gates` admits every gate.
pub(super) fn scan_decision_projections(
    rt: &Run,
    gates: &[DecisionGate],
    task_id: Option<&str>,
    scan: DecisionScan,
) -> Result<ScannedDecisions, OrbitError> {
    let DecisionScan {
        include_closed,
        tolerate_unreadable,
        population,
        derive,
    } = scan;
    let ids: Vec<String> = match task_id {
        Some(task_id) => vec![task_id.to_string()],
        None => decision_scan_task_ids(rt.stored(), population)?,
    };
    // Proofs are per partition and cover the whole bundle, including
    // terminal tasks. Only clean, closed projections can skip a read.
    let use_cache = task_id.is_none() && !rt.stored().task().held_by_owner();
    let stamps = if use_cache {
        task::task_bundle_stamps(rt.stored(), &ids)
    } else {
        Default::default()
    };
    let mut snapshots = if use_cache {
        let tasks = rt.stored().stores().tasks();
        match population {
            ScanPopulation::Registered => tasks.task_decision_snapshots(),
            ScanPopulation::Open => tasks.task_decision_snapshots_for(&ids),
        }
        .unwrap_or_else(|error| {
            tracing::debug!(%error, "decision snapshots unavailable");
            Default::default()
        })
    } else {
        Default::default()
    };
    let projection_key = if use_cache {
        decision_projection_key(rt.host())
    } else {
        String::new()
    };
    let now = chrono::Utc::now();
    let mut listing = ScannedDecisions::default();
    let mut observed = Vec::new();
    for id in ids {
        let stamp = stamps.get(&id);
        let cached = snapshots.remove(&id).filter(|snapshot| {
            stamp == Some(&snapshot.stamp)
                && snapshot.projection_key == projection_key
                && now >= snapshot.observed_at
                && settled_by_bundle(&snapshot.requests)
        });
        let (requests, history) = match cached {
            Some(snapshot) if snapshot.history.len() == snapshot.requests.len() => {
                (snapshot.requests, snapshot.history)
            }
            Some(snapshot) => {
                let history = snapshot
                    .requests
                    .iter()
                    .map(DecisionHistoryProjection::of)
                    .collect();
                (snapshot.requests, history)
            }
            None => {
                let policy = if tolerate_unreadable {
                    PilotEvidencePolicy::IsolateUnreadable
                } else {
                    PilotEvidencePolicy::Strict
                };
                let read = get_task_decision_requests_for_scan(rt, &id, derive, policy);
                let TaskDecisionRead {
                    projected,
                    observed_at,
                    stamp,
                } = if tolerate_unreadable {
                    let read = classify_damaged_bundle(rt.stored(), &id, read);
                    let Some(read) = decision_bundle_scan_result(read, &id, &mut listing.warnings)?
                    else {
                        continue;
                    };
                    read
                } else {
                    read?
                };
                if let Some(cause) = projected.unreadable_pilot_evidence {
                    listing
                        .warnings
                        .push(unreadable_pilot_evidence_warning(&id, &cause));
                    continue;
                }
                let requests = projected.requests;
                let history: Vec<DecisionHistoryProjection> =
                    requests.iter().map(DecisionHistoryProjection::of).collect();
                if use_cache
                    && let Some(stamp) = stamp
                    && (derive || settled_by_bundle(&requests))
                {
                    observed.push(TaskDecisionSnapshot {
                        task_id: id,
                        stamp,
                        projection_key: projection_key.clone(),
                        observed_at,
                        requests: requests.clone(),
                        history: history.clone(),
                    });
                }
                (requests, history)
            }
        };
        for (request, history) in requests.into_iter().zip(history) {
            if !gates.is_empty() && !gates.contains(&request.gate) {
                continue;
            }
            if !include_closed && request.state != DecisionRequestState::Open {
                continue;
            }
            listing.requests.push(ScannedDecision { request, history });
        }
    }
    record_decision_snapshots(rt.stored(), &observed);
    listing.requests.sort_by(|a, b| {
        (a.request.raised_at, &a.request.id).cmp(&(b.request.raised_at, &b.request.id))
    });
    Ok(listing)
}

/// A bundle directory that lost its `task.yaml` but still holds data reads as
/// `NotFound`. Reclassify that as corruption, so a scan reports the task
/// instead of treating it as gone.
fn classify_damaged_bundle<T>(
    rt: &Stored,
    task_id: &str,
    result: Result<T, OrbitError>,
) -> Result<T, OrbitError> {
    let missing = matches!(
        &result,
        Err(OrbitError::NotFound {
            kind: orbit_common::NotFoundKind::Task,
            id,
            ..
        }) if id == task_id
    );
    // A remote owner's bundles are not on this host.
    if missing
        && !rt.task().held_by_owner()
        && let Some(path) = rt.stores().tasks().damaged_task_bundle_dir(task_id)?
    {
        return Err(OrbitError::TaskBundleCorrupt {
            task_id: task_id.to_string(),
            path: path.to_string_lossy().into_owned(),
            reason: "the bundle directory holds data but has no task.yaml".to_string(),
            payload_fault: None,
        });
    }
    result
}

/// A registered task's bundle may be absent or an unpublished stub. Match the
/// store's aggregate listing behavior by omitting that task; a damaged bundle
/// is classified first by [`classify_damaged_bundle`], and an explicitly
/// scoped lookup remains strict.
fn decision_bundle_scan_result<T>(
    result: Result<T, OrbitError>,
    task_id: &str,
    warnings: &mut Vec<String>,
) -> Result<Option<T>, OrbitError> {
    match result {
        Err(OrbitError::NotFound {
            kind: orbit_common::NotFoundKind::Task,
            id,
            ..
        }) if id == task_id => Ok(None),
        result => task_bundle_scan_result(result, warnings),
    }
}

/// Whether an unchanged bundle proves `requests` unchanged: none is open, and
/// none has a plugin apply, a consensus route or a pending act, which can read
/// as changed without a bundle write.
fn settled_by_bundle(requests: &[DecisionRequest]) -> bool {
    requests.iter().all(|request| {
        request.state != DecisionRequestState::Open
            && request.gate != DecisionGate::PluginRequest
            && request.consensus_route().is_none()
            && !request.has_pending_act()
    })
}

/// A scan needs ids, not every envelope's fields. Keep the full task
/// population even for open-only reads: terminal bundles must still warn
/// when corrupt. Registrations provide the complete population; this
/// scan's whole-bundle proofs and reads supply freshness and validation,
/// without a second envelope-index freshness pass. Other backends fall
/// back to metadata, as do workers whose reads must route through the owner.
///
/// [`ScanPopulation::Open`] narrows the ids to the open tasks instead.
fn decision_scan_task_ids(
    rt: &Stored,
    population: ScanPopulation,
) -> Result<Vec<String>, OrbitError> {
    if population == ScanPopulation::Open {
        let open = TaskListFilter {
            statuses: Some(
                TaskStatus::ALL
                    .into_iter()
                    .filter(|status| !status.is_terminal())
                    .collect(),
            ),
            ..TaskListFilter::default()
        };
        return Ok(rt
            .task()
            .open_metadata_covering(&open)?
            .into_iter()
            .map(|task| task.id)
            .collect());
    }
    if !rt.task().held_by_owner() {
        if !rt.task().reads_visible() {
            return Ok(Vec::new());
        }
        return rt.stores().tasks().registered_task_bundle_ids();
    }
    Ok(task::list_task_metadata(rt)?
        .into_iter()
        .map(|task| task.id)
        .collect())
}

pub(super) fn unreadable_pilot_evidence_warning(task_id: &str, cause: &str) -> String {
    format!("task {task_id}: decision requests not read, unreadable pilot evidence: {cause}")
}

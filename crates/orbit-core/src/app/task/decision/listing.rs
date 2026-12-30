//! Decision request reads and surface projections.

use orbit_common::{DecisionRefusalCode, NotFoundKind, OrbitError};
use orbit_store::contract::{TaskDecisionSnapshot, TaskListFilter};
use orbit_types::task::{
    ActCouncilState, DecisionGate, DecisionHistoryProjection, DecisionRequest,
    DecisionRequestState, TaskStatus,
};
use serde_json::{Value, json};

use super::wording::{shown_answer, shown_human_action};
use crate::app::port::TaskJob;
use crate::app::task;
use crate::app::task::decision::query::PilotEvidencePolicy;
use crate::app::task::task_bundle_scan_result;
use crate::app::tool_call::ToolInvocationPort;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;

/// The page size of a listing that includes a closed state when the caller
/// names none.
pub const DEFAULT_CLOSED_DECISION_LIMIT: usize = 50;

/// The largest page a decision listing serves.
pub const MAX_DECISION_LIMIT: usize = 200;

const DECISION_STATES: [DecisionRequestState; 4] = [
    DecisionRequestState::Open,
    DecisionRequestState::Answered,
    DecisionRequestState::Superseded,
    DecisionRequestState::Expired,
];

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

/// Which existing decision-list envelope a surface serves.
///
/// The records, count and warnings are identical; only the envelope
/// field names differ, because both are established consumer contracts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionListProfile {
    /// CLI / MCP tool envelope: `requests` / `count`.
    Tool,
    /// Dashboard HTTP envelope: `items` / `total`.
    Dashboard,
}

/// The raw parameters of one `decision.list` call, as a surface parsed
/// them. `crate::app::task::list_decision_requests_projected` validates them.
#[derive(Debug, Clone, Default)]
pub struct DecisionListQuery {
    /// Effective states to admit; empty means `open`, or every state with
    /// `include_closed`.
    pub states: Vec<String>,
    /// Gate names to admit; empty admits every gate.
    pub gates: Vec<String>,
    /// Only requests on this task.
    pub task_id: Option<String>,
    /// Only requests carrying exactly this topic.
    pub topic: Option<String>,
    /// Every whitespace-separated term must appear in the searchable text.
    pub q: Option<String>,
    /// `full` (default), `summary`, or `board`: the dashboard's local
    /// pending summaries, with answer options deferred to the request's
    /// own read.
    pub projection: Option<String>,
    /// Page size, 1 to `MAX_DECISION_LIMIT`.
    pub limit: Option<usize>,
    /// Matches to skip before the page.
    pub offset: Option<usize>,
    /// Admit every state when `states` is empty.
    pub include_closed: bool,
}

/// One page of decision requests matching a text query, for search.
#[derive(Debug, Default)]
pub(crate) struct DecisionHistoryMatches {
    /// The newest matches first, at most the requested count.
    pub(crate) matches: Vec<DecisionHistoryProjection>,
    /// Per-task bundle corruption and unreadable pilot evidence encountered
    /// during the scan.
    pub(crate) warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecisionListProjection {
    Full,
    Summary,
    Board,
}

/// A validated [`DecisionListQuery`].
struct DecisionListPlan {
    states: Vec<DecisionRequestState>,
    gates: Vec<DecisionGate>,
    projection: DecisionListProjection,
    limit: Option<usize>,
    offset: Option<usize>,
}

impl DecisionListPlan {
    fn parse(query: &DecisionListQuery) -> Result<Self, OrbitError> {
        let gates = query
            .gates
            .iter()
            .map(|name| {
                DecisionGate::from_name(name).ok_or_else(|| {
                    OrbitError::InvalidInput(format!(
                        "unknown decision gate `{name}`; expected act_request, agent_request, block_triage, consensus_call, consensus_decision, model_answer_review, pilot_admission, plugin_request, proposed_approval, resident_authority, review_approval or script_grant"
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut states = query
            .states
            .iter()
            .map(|name| {
                DECISION_STATES
                    .into_iter()
                    .find(|state| state.as_str() == name)
                    .ok_or_else(|| {
                        OrbitError::InvalidInput(format!(
                            "unknown decision state `{name}`; expected open, answered, superseded or expired"
                        ))
                    })
            })
            .collect::<Result<Vec<_>, _>>()?;
        if states.is_empty() {
            states = if query.include_closed {
                DECISION_STATES.to_vec()
            } else {
                vec![DecisionRequestState::Open]
            };
        }
        let projection = match query.projection.as_deref() {
            None | Some("full") => DecisionListProjection::Full,
            Some("summary") => DecisionListProjection::Summary,
            Some("board") => DecisionListProjection::Board,
            Some(other) => {
                return Err(OrbitError::InvalidInput(format!(
                    "unknown decision projection `{other}`; expected full, summary or board"
                )));
            }
        };
        if let Some(limit) = query.limit
            && !(1..=MAX_DECISION_LIMIT).contains(&limit)
        {
            return Err(OrbitError::InvalidInput(format!(
                "decision `limit` must be 1 to {MAX_DECISION_LIMIT}, got {limit}"
            )));
        }
        Ok(Self {
            states,
            gates,
            projection,
            limit: query.limit,
            offset: query.offset,
        })
    }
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
enum ScanPopulation {
    /// Every registered task, so a corrupt finished bundle still warns.
    Registered,
    /// Tasks in a non-terminal status only, at no cost per finished task.
    Open,
}

/// Which requests a workspace scan reads, and how.
#[derive(Clone, Copy)]
struct DecisionScan {
    include_closed: bool,
    /// Leave out and report a task with a corrupt bundle or unreadable
    /// pilot evidence instead of failing the scan.
    tolerate_unreadable: bool,
    /// Which tasks a scan without a `task_id` reads.
    population: ScanPopulation,
    /// Derive evidence-dependent answers. A scan without them reads local
    /// records only, and records no snapshot: cached snapshots hold the
    /// derived projection.
    derive: bool,
}

/// One scanned request with its history projection.
struct ScannedDecision {
    request: DecisionRequest,
    history: DecisionHistoryProjection,
}

#[derive(Default)]
struct ScannedDecisions {
    requests: Vec<ScannedDecision>,
    warnings: Vec<String>,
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
    let read = super::query::get_task_decision_requests_for_scan(
        rt,
        task_id,
        false,
        PilotEvidencePolicy::IsolateUnreadable,
    );
    let Some((projected, _)) = task_bundle_scan_result(read, &mut warnings)? else {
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

/// Open agent-raised requests (`agent_request` and `act_request`) across
/// readable tasks in the workspace, tolerating unrelated corrupt bundles or
/// unreadable pilot evidence and reading local records only.
pub(super) fn list_open_agent_decision_requests(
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

/// The shared `decision.list` operation every surface serves.
///
/// Owns parameter validation, the warning-tolerant listing, the
/// state, gate, topic and text filters, ordering, paging, the record
/// or summary projection, counts and warnings. Surfaces keep only their
/// input parser and renderer: they pass the raw [`DecisionListQuery`]
/// they parsed, plus the [`DecisionListProfile`] whose envelope they
/// serve, and render the returned JSON unchanged.
///
/// Invalid input is refused before any bundle is read. An open-only
/// listing is oldest first and unbounded unless `limit` is given; any
/// other listing is newest first by answer time, else raise time, and
/// returns at most [`DEFAULT_CLOSED_DECISION_LIMIT`] requests unless
/// `limit` says otherwise. The Tool envelope is `{requests, count}` and
/// the Dashboard envelope is `{items, total}`; a paged listing adds
/// `truncated`, and the Tool envelope's `total`, the count of all
/// matches. A non-empty `warnings` list is added to either.
pub fn list_decision_requests_projected(
    rt: &Run,
    query: &DecisionListQuery,
    profile: DecisionListProfile,
) -> Result<Value, OrbitError> {
    let plan = DecisionListPlan::parse(query)?;
    let include_closed = plan
        .states
        .iter()
        .any(|state| *state != DecisionRequestState::Open);
    let tolerate_unreadable = query.task_id.is_none();
    let scan = DecisionScan {
        include_closed,
        tolerate_unreadable,
        population: ScanPopulation::Registered,
        derive: plan.projection != DecisionListProjection::Board,
    };
    let mut scanned = scan_decision_projections(rt, &plan.gates, query.task_id.as_deref(), scan)?;
    scanned.requests.retain(|row| {
        row.request.state != DecisionRequestState::Open || row.request.awaits_operator()
    });
    scanned.requests.retain(|scanned| {
        plan.states.contains(&scanned.request.state)
            && query
                .topic
                .as_deref()
                .is_none_or(|topic| scanned.request.topic.as_deref() == Some(topic))
            && query
                .q
                .as_deref()
                .is_none_or(|q| scanned.history.matches(q))
    });
    if include_closed {
        scanned.requests.sort_by(|a, b| {
            (b.history.closed_at(), b.request.raised_at, &b.request.id).cmp(&(
                a.history.closed_at(),
                a.request.raised_at,
                &a.request.id,
            ))
        });
    }
    let total = scanned.requests.len();
    let limit = plan
        .limit
        .or(include_closed.then_some(DEFAULT_CLOSED_DECISION_LIMIT));
    let offset = plan.offset.unwrap_or_default();
    let paged = limit.is_some() || plan.offset.is_some();
    let page = scanned
        .requests
        .iter()
        .skip(offset)
        .take(limit.unwrap_or(usize::MAX));
    let rows = match plan.projection {
        DecisionListProjection::Full => page
            .map(|scanned| decision_request_json(&scanned.request))
            .collect::<Vec<_>>(),
        DecisionListProjection::Summary => page
            .map(|scanned| serde_json::to_value(&scanned.history.row).unwrap_or(Value::Null))
            .collect::<Vec<_>>(),
        DecisionListProjection::Board => page
            .map(|scanned| {
                let mut entry = board_decision_json(&scanned.request);
                entry["task_id"] = json!(scanned.request.task_id);
                entry["state"] = json!(scanned.request.state.as_str());
                entry
            })
            .collect::<Vec<_>>(),
    };
    let count = rows.len();
    let truncated = offset.saturating_add(count) < total;
    let mut value = match profile {
        DecisionListProfile::Tool => json!({ "requests": rows, "count": count }),
        DecisionListProfile::Dashboard => json!({ "items": rows, "total": total }),
    };
    if paged {
        if profile == DecisionListProfile::Tool {
            value["total"] = json!(total);
        }
        value["truncated"] = json!(truncated);
    }
    if !scanned.warnings.is_empty() {
        value["warnings"] = json!(scanned.warnings);
    }
    Ok(value)
}

/// The `limit` newest requests in `states` whose searchable text holds
/// every term of `query`: the scan behind the `decision` search kind.
/// It reads the closed-request projections [`list_decision_requests_projected`]
/// reads, writes nothing, and reports unreadable tasks in `warnings`.
pub(crate) fn search_decision_history(
    rt: &Run,
    query: &str,
    states: &[DecisionRequestState],
    limit: usize,
) -> Result<DecisionHistoryMatches, OrbitError> {
    let include_closed = states
        .iter()
        .any(|state| *state != DecisionRequestState::Open);
    let mut scanned = scan_decision_projections(
        rt,
        &[],
        None,
        DecisionScan {
            include_closed,
            tolerate_unreadable: true,
            population: ScanPopulation::Registered,
            derive: true,
        },
    )?;
    scanned.requests.retain(|scanned| {
        states.contains(&scanned.request.state) && scanned.history.matches(query)
    });
    scanned.requests.sort_by(|a, b| {
        (b.history.closed_at(), b.request.raised_at, &b.request.id).cmp(&(
            a.history.closed_at(),
            a.request.raised_at,
            &a.request.id,
        ))
    });
    Ok(DecisionHistoryMatches {
        matches: scanned
            .requests
            .into_iter()
            .take(limit)
            .map(|scanned| scanned.history)
            .collect(),
        warnings: scanned.warnings,
    })
}

/// One request as `orbit.decision` action `show` and the dashboard serve it,
/// refused as not found when no task in the workspace carries it.
/// `task_hint` names the task a caller saw it on (the dashboard's board
/// row); it is verified on that task's local records, and a hint naming a
/// task that does not carry the request falls back to the owner lookup.
/// Only the owner's requests have their answer eligibility derived. When
/// that evidence cannot be read (a forge outage), the request is served
/// from local records with its stored answers and `derived_answers: {state:
/// "unavailable", reason}`, so the prompt and the answers that need no such
/// evidence stay available.
pub fn decision_request_shown(
    rt: &Run,
    request_id: &str,
    task_hint: Option<&str>,
) -> Result<Value, OrbitError> {
    let (owner, local) = find_decision_request(rt, request_id, task_hint, false)?
        .ok_or_else(|| decision_request_not_found(request_id))?;
    match super::query::get_task_decision_requests(rt, &owner) {
        Ok(requests) => requests
            .into_iter()
            .find(|request| request.id == request_id)
            .map(|mut request| {
                #[cfg(feature = "test-support")]
                super::answering::answer_checkpoint::notify();
                let mut resume_check = None;
                if request.state == DecisionRequestState::Open
                    && request.gate == DecisionGate::BlockTriage
                    && let Ok(task) = task::observe_task(rt.stored(), &owner)
                    && let Ok(history) = task::get_task_history(rt.stored(), &owner)
                {
                    super::admissibility::check_waiting_recommendation(
                        rt,
                        &task,
                        &history,
                        &mut request,
                    );
                    resume_check = super::admissibility::decision_resume_check_json(
                        rt, &task, &history, &request,
                    );
                }
                let mut value = decision_request_json(&request);
                if let Some(resume_check) = resume_check {
                    value["resume_check"] = resume_check;
                }
                super::act::attach_act_cards(
                    rt,
                    &TaskJob(rt),
                    &request,
                    &mut value,
                    &|act| {
                        let session = super::act::operator_session(rt.base());
                        rt.dry_run_tool(&act.tool, &act.input, session)
                    },
                    // From local records; `None` when they cannot be read.
                    &|digest| {
                        let scan = DecisionScan {
                            include_closed: true,
                            tolerate_unreadable: true,
                            population: ScanPopulation::Registered,
                            derive: false,
                        };
                        scan_decision_projections(rt, &[DecisionGate::ActRequest], None, scan)
                            .ok()
                            .map(|scanned| approvals_of_act(&scanned, digest))
                    },
                );
                value
            })
            .ok_or_else(|| decision_request_not_found(request_id)),
        Err(
            error @ OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            },
        ) => Err(error),
        Err(error) => {
            tracing::warn!(
                %error,
                request_id,
                task_id = %owner,
                "decision answer evidence unavailable"
            );
            let mut value = decision_request_json(&local);
            value["derived_answers"] = json!({
                "state": "unavailable",
                "reason": error.to_string(),
            });
            Ok(value)
        }
    }
}

fn decision_request_not_found(request_id: &str) -> OrbitError {
    OrbitError::decision_refused(
        DecisionRefusalCode::RequestNotFound,
        format!(
            "no decision request `{request_id}` in this workspace; see {}",
            "`orbit decision list --all` or `orbit.decision` with action `list` and `include_closed: true` for valid request IDs"
        ),
    )
}

/// Projection inputs outside the bundle. A different tool registry or
/// native platform must not reuse a pilot
/// request's closed state from another runtime. Bump the version when
/// changing decision folding semantics across binary versions.
pub(crate) fn decision_projection_key(rt: &Host) -> String {
    let mut tools = rt.allowlist_known_tool_names();
    tools.sort();
    orbit_common::security::release::sha256_hex(
        json!(["decision-projection-v7", std::env::consts::OS, tools])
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

/// The board's `open_decisions`: each open request as a
/// [`board_decision_json`] summary. `requests` is the local fold of the
/// already-loaded records, which derives no answer eligibility, so a board
/// read never runs remote Git or a forge client.
pub(crate) fn open_decision_summaries_json(requests: &[DecisionRequest]) -> Value {
    Value::Array(
        requests
            .iter()
            .filter(|request| request.state == DecisionRequestState::Open)
            .map(board_decision_json)
            .collect(),
    )
}

/// How many of the scanned act requests were approved with an act of
/// `digest`.
fn approvals_of_act(scanned: &ScannedDecisions, digest: &str) -> usize {
    scanned
        .requests
        .iter()
        .filter(|scanned| {
            let request = &scanned.request;
            request
                .resolution
                .as_ref()
                .and_then(|resolution| request.answer(&resolution.answer_id))
                .is_some_and(|answer| answer.acts.iter().any(|act| act.digest() == digest))
        })
        .count()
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
fn scan_decision_projections(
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
        // A plugin apply, a consensus route or a pending act can read as
        // changed without a bundle write, so such a snapshot is read again.
        let cached = snapshots.remove(&id).filter(|snapshot| {
            stamp == Some(&snapshot.stamp)
                && snapshot.projection_key == projection_key
                && now >= snapshot.observed_at
                && snapshot.requests.iter().all(|request| {
                    request.state != DecisionRequestState::Open
                        && request.gate != DecisionGate::PluginRequest
                        && request.consensus_route().is_none()
                        && !request.has_pending_act()
                })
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
                let read =
                    super::query::get_task_decision_requests_for_scan(rt, &id, derive, policy);
                let (projected, observed_at) = if tolerate_unreadable {
                    let Some(read) = task_bundle_scan_result(read, &mut listing.warnings)? else {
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
                if let Some(stamp) = stamp.filter(|_| derive) {
                    observed.push(TaskDecisionSnapshot {
                        task_id: id,
                        stamp: stamp.clone(),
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
        if let Some(ids) = rt.stores().tasks().registered_task_bundle_ids()? {
            return Ok(ids);
        }
    }
    Ok(task::list_task_metadata(rt)?
        .into_iter()
        .map(|task| task.id)
        .collect())
}

/// One decision request by id, with its effective state, or `None`
/// when no task in the workspace carries it.
pub fn get_decision_request(
    rt: &Run,
    request_id: &str,
) -> Result<Option<DecisionRequest>, OrbitError> {
    Ok(find_decision_request(rt, request_id, None, true)?.map(|(_, request)| request))
}

/// The task that carries `request_id` and the request as read there.
/// Candidates are `task_hint`, then the owner index, each verified on its
/// own requests; otherwise a local scan of the workspace finds the owner.
/// IDs are opaque hashes: older bundles or a lost opportunistic index write
/// need discovery once; later lookups read the owner. Discovery reads local
/// records only. With `derive`, the request is read with the answers its
/// owner's candidate, review and forge evidence makes eligible; without it,
/// no remote read runs.
pub(crate) fn find_decision_request(
    rt: &Run,
    request_id: &str,
    task_hint: Option<&str>,
    derive: bool,
) -> Result<Option<(String, DecisionRequest)>, OrbitError> {
    let read = |task_id: &str| {
        let requests = if derive {
            super::query::get_task_decision_requests(rt, task_id)
        } else {
            super::query::get_task_decision_requests_for_scan(
                rt,
                task_id,
                false,
                PilotEvidencePolicy::Strict,
            )
            .map(|(projected, _)| projected.requests)
        };
        match requests {
            Ok(requests) => Ok(requests
                .into_iter()
                .find(|request| request.id == request_id)),
            Err(OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            }) => Ok(None),
            Err(error) => Err(error),
        }
    };
    let indexed = if rt.stored().task().held_by_owner() || !rt.stored().task().reads_visible() {
        None
    } else {
        rt.stored()
            .stores()
            .tasks()
            .decision_request_task_id(request_id)
            .unwrap_or_else(|error| {
                tracing::debug!(%error, "decision request owner unavailable");
                None
            })
    };
    for task_id in task_hint.map(str::to_string).into_iter().chain(indexed) {
        if let Some(request) = read(&task_id)? {
            return Ok(Some((task_id, request)));
        }
    }
    let scan = DecisionScan {
        include_closed: true,
        tolerate_unreadable: false,
        population: ScanPopulation::Registered,
        derive: false,
    };
    let Some(scanned) = scan_decision_projections(rt, &[], None, scan)?
        .requests
        .into_iter()
        .find(|scanned| scanned.request.id == request_id)
    else {
        return Ok(None);
    };
    let owner = scanned.request.task_id.clone();
    if !derive {
        return Ok(Some((owner, scanned.request)));
    }
    Ok(read(&owner)?.map(|request| (owner, request)))
}

/// The task's open decision requests in the compact show form: id,
/// gate, answer ids and expiry per request.
pub fn open_decisions_json(rt: &Run, task_id: &str) -> Result<Value, OrbitError> {
    Ok(open_decisions_compact_json(
        &super::query::get_task_decision_requests(rt, task_id)?,
    ))
}

/// [`open_decisions_json`] for one row of a task listing: unreadable pilot
/// evidence makes the value `null` (unknown) and adds the decision listing's
/// warning for the task, so the other rows are still served.
pub(crate) fn listed_open_decisions_json(
    rt: &Run,
    task_id: &str,
    warnings: &mut Vec<String>,
) -> Result<Value, OrbitError> {
    let projected = super::query::read_task_decision_requests(
        rt,
        task_id,
        PilotEvidencePolicy::IsolateUnreadable,
    )?;
    if let Some(cause) = projected.unreadable_pilot_evidence {
        warnings.push(unreadable_pilot_evidence_warning(task_id, &cause));
        return Ok(Value::Null);
    }
    Ok(open_decisions_compact_json(&projected.requests))
}

fn unreadable_pilot_evidence_warning(task_id: &str, cause: &str) -> String {
    format!("task {task_id}: decision requests not read, unreadable pilot evidence: {cause}")
}

/// [`open_decisions_json`] over requests the caller already read.
pub(crate) fn open_decisions_compact_json(requests: &[DecisionRequest]) -> Value {
    Value::Array(
        requests
            .iter()
            .filter(|request| request.state == DecisionRequestState::Open)
            .map(open_decision_json)
            .collect(),
    )
}

/// Attach projected `open_decisions` and, when unreadable pilot evidence
/// prevented checking a pending pilot-admission request, `open_decisions_error`.
///
/// Requests that do not depend on pilot evidence stay visible in
/// `open_decisions`. When none are open and pilot evidence was unreadable,
/// `open_decisions` is explicitly `null` (unknown) rather than omitted so
/// callers can distinguish "unknown" from "no open decisions".
pub(crate) fn insert_projected_open_decisions(
    object: &mut serde_json::Map<String, Value>,
    open: Value,
    unreadable_pilot_evidence: Option<String>,
) {
    let has_open = open.as_array().is_some_and(|items| !items.is_empty());
    match (has_open, unreadable_pilot_evidence) {
        (true, None) => {
            object.insert("open_decisions".into(), open);
            object.remove("open_decisions_error");
        }
        (true, Some(error)) => {
            object.insert("open_decisions".into(), open);
            object.insert("open_decisions_error".into(), Value::String(error));
        }
        (false, Some(error)) => {
            object.insert("open_decisions".into(), Value::Null);
            object.insert("open_decisions_error".into(), Value::String(error));
        }
        (false, None) => {
            object.remove("open_decisions");
            object.remove("open_decisions_error");
        }
    }
}

/// JSON for one request as the decision surfaces serve it: the stored
/// record with its effective (derived) state. While it is open, each answer
/// carries `undo`, and `recommendation` names the recommended answer with its
/// source; `recommended` alone does not say that Orbit checked it. An answered plugin request
/// also carries its derived `apply_state`, with the plugin's `apply_code`
/// and `apply_summary` once the apply step recorded them. An act council's
/// ballots are sealed until the request closes: while it is open the panel
/// shows `votes_cast` in their place, and the tally only once a council
/// that is not in shadow has handed the request to the operator.
pub(crate) fn decision_request_json(request: &DecisionRequest) -> Value {
    let mut value = serde_json::to_value(request).unwrap_or_else(|_| {
        json!({
            "id": request.id,
            "task_id": request.task_id,
            "gate": request.gate.as_str(),
            "risk_tier": request.risk_tier,
            "category": request.category,
            "state": request.state.as_str(),
        })
    });
    if request.state == DecisionRequestState::Open {
        value["recommendation"] = json!(request.marks.recommendation);
        for (index, answer) in request.answers.iter().enumerate() {
            if let Some(shown) = value.pointer_mut(&format!("/answers/{index}")) {
                let (label, consequence) = shown_answer(request, answer);
                shown["label"] = json!(label);
                shown["consequence"] = json!(consequence);
                shown["undo"] = json!(request.marks.undo.get(&answer.id));
            }
        }
        if let Some(action) = shown_human_action(request) {
            value["human_action"] = json!(action);
        }
    }
    if let (Some(apply), Some(fields)) = (request.apply(), value.as_object_mut()) {
        fields.insert("apply_state".into(), json!(apply.state.as_str()));
        if let Some(code) = &apply.code {
            fields.insert("apply_code".into(), json!(code));
        }
        if let Some(summary) = &apply.summary {
            fields.insert("apply_summary".into(), json!(summary));
        }
    }
    if request.state == DecisionRequestState::Open
        && let Some(council) = &request.act_council
        && let Some(panel) = value
            .pointer_mut("/act_council/panel")
            .and_then(Value::as_object_mut)
    {
        panel.remove("ballots");
        if council.shadow || council.state != ActCouncilState::ToOperator {
            panel.remove("tally");
        }
        panel.insert("votes_cast".into(), json!(council.panel.ballots.len()));
    }
    value
}

/// The board's summary of one open request: its identity, gate, binding,
/// prompt, human action and expiry, with `options_state: "deferred"` in
/// place of answers. The answers, their eligibility and the risk tier they
/// set come from the request's own read (`GET /api/decisions/{id}`).
pub(crate) fn board_decision_json(request: &DecisionRequest) -> Value {
    let mut entry = json!({
        "id": request.id,
        "gate": request.gate.as_str(),
        "binding": request.binding,
        "category": request.category,
        "expires_at": request.expires_at.to_rfc3339(),
        "options_state": "deferred",
    });
    if let Some(summary) = &request.summary {
        entry["summary"] = json!(summary);
    }
    if !request.wait_history.is_empty() {
        entry["wait_history"] = json!(request.wait_history);
    }
    if let Some(act) = request.act {
        entry["act"] = json!(act);
    }
    if let Some(action) = shown_human_action(request) {
        entry["human_action"] = json!(action);
    }
    if let Some(topic) = &request.topic {
        entry["topic"] = json!(topic);
    }
    entry
}

/// The compact `open_decisions[]` entry `orbit.task.show` carries: the
/// request id, its gate, the answer ids a surface may offer, expiry, and the
/// decision card: the short `summary`, the `human_action` of a request only a
/// person outside Orbit can resolve, the `operator_detail` behind both, and
/// `options` (each answer's id, label,
/// consequence, `undo` mark and whether it is the `recommended` one, with
/// `recommendation` naming the source) so a surface renders
/// one button per option without a second read.
pub(crate) fn open_decision_json(request: &DecisionRequest) -> Value {
    let recommended = request.recommended.as_deref();
    let mut entry = json!({
        "id": request.id,
        "gate": request.gate.as_str(),
        "binding": request.binding,
        "risk_tier": request.risk_tier,
        "category": request.category,
        "answers": request
            .answers
            .iter()
            .map(|answer| answer.id.clone())
            .collect::<Vec<_>>(),
        "options": request
            .answers
            .iter()
            .map(|answer| {
                let (label, consequence) = shown_answer(request, answer);
                json!({
                    "id": answer.id,
                    "label": label,
                    "consequence": consequence,
                    "risk_tier": answer.risk_tier,
                    "recommended": recommended == Some(answer.id.as_str()),
                    "undo": request.marks.undo.get(&answer.id),
                })
            })
            .collect::<Vec<_>>(),
        "recommendation": request.marks.recommendation,
        "expires_at": request.expires_at.to_rfc3339(),
    });
    if let Some(summary) = &request.summary {
        entry["summary"] = json!(summary);
    }
    if !request.wait_history.is_empty() {
        entry["wait_history"] = json!(request.wait_history);
    }
    if let Some(act) = request.act {
        entry["act"] = json!(act);
    }
    if let Some(action) = shown_human_action(request) {
        entry["human_action"] = json!(action);
    }
    if let Some(detail) = &request.operator_detail {
        entry["operator_detail"] = json!(detail);
    }
    if let Some(topic) = &request.topic {
        entry["topic"] = json!(topic);
    }
    if let Some(call) = &request.consensus_call {
        entry["consensus_call"] = json!(call);
    }
    if let Some(decision) = &request.consensus_decision {
        entry["consensus_decision"] = json!(decision);
    }

    entry
}

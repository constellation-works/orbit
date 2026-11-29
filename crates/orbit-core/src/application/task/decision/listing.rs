//! Decision request reads and surface projections.

use orbit_common::{DecisionRefusalCode, NotFoundKind, OrbitError};
use orbit_store::contract::TaskDecisionSnapshot;
use orbit_types::task::{
    ArtifactManifestFileV2, DecisionGate, DecisionHistoryProjection, DecisionRequest,
    DecisionRequestState, Task, TaskComment, TaskHistoryEntry,
};
use serde_json::{Value, json};

use crate::OrbitRuntime;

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

/// Decision requests readable in a workspace scan, with corrupt bundles
/// identified separately so a partial result never looks complete.
#[derive(Debug, Default)]
pub struct DecisionRequestListing {
    /// Matching requests, oldest first.
    pub requests: Vec<DecisionRequest>,
    /// Per-task bundle corruption encountered during the scan.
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
/// them. `OrbitRuntime::list_decision_requests_projected` validates them.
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
    /// `full` (default) or `summary`.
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
    /// Per-task bundle corruption encountered during the scan.
    pub(crate) warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecisionListProjection {
    Full,
    Summary,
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
                        "unknown decision gate `{name}`; expected agent_request, block_triage, model_answer_review, pilot_admission, plugin_request, proposed_approval, resident_authority, review_approval or script_grant"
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
            Some(other) => {
                return Err(OrbitError::InvalidInput(format!(
                    "unknown decision projection `{other}`; expected full or summary"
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

impl OrbitRuntime {
    /// Decision requests across the workspace, oldest first. Open requests
    /// only unless `include_closed`; `gate` and `task_id` narrow the list.
    /// Strict: any unreadable bundle fails the call. Listing surfaces use
    /// [`Self::list_decision_requests_with_warnings`] for partial results.
    pub fn list_decision_requests(
        &self,
        gate: Option<DecisionGate>,
        task_id: Option<&str>,
        include_closed: bool,
    ) -> Result<Vec<DecisionRequest>, OrbitError> {
        Ok(self
            .scan_decision_requests(gate, task_id, include_closed, false)?
            .requests)
    }

    /// List readable requests and warn for corrupt bundles in a workspace
    /// scan. An explicit `task_id` stays strict, as do non-corruption errors.
    pub fn list_decision_requests_with_warnings(
        &self,
        gate: Option<DecisionGate>,
        task_id: Option<&str>,
        include_closed: bool,
    ) -> Result<DecisionRequestListing, OrbitError> {
        self.scan_decision_requests(gate, task_id, include_closed, task_id.is_none())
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
        &self,
        query: &DecisionListQuery,
        profile: DecisionListProfile,
    ) -> Result<Value, OrbitError> {
        let plan = DecisionListPlan::parse(query)?;
        let include_closed = plan
            .states
            .iter()
            .any(|state| *state != DecisionRequestState::Open);
        let tolerate_corrupt = query.task_id.is_none();
        let mut scanned = self.scan_decision_projections(
            &plan.gates,
            query.task_id.as_deref(),
            include_closed,
            tolerate_corrupt,
        )?;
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
    /// It reads the closed-request projections [`Self::list_decision_requests_projected`]
    /// reads, writes nothing, and tolerates corrupt bundles into `warnings`.
    pub(crate) fn search_decision_history(
        &self,
        query: &str,
        states: &[DecisionRequestState],
        limit: usize,
    ) -> Result<DecisionHistoryMatches, OrbitError> {
        let include_closed = states
            .iter()
            .any(|state| *state != DecisionRequestState::Open);
        let mut scanned = self.scan_decision_projections(&[], None, include_closed, true)?;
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

    /// One request as `orbit.decision` action `show` and
    /// `GET /api/decisions/{id}` serve it, refused as not found when no task
    /// in the workspace carries it.
    pub fn decision_request_shown(&self, request_id: &str) -> Result<Value, OrbitError> {
        let request = self.get_decision_request(request_id)?.ok_or_else(|| {
            OrbitError::decision_refused(
                DecisionRefusalCode::RequestNotFound,
                format!(
                    "no decision request `{request_id}` in this workspace; see {}",
                    "`orbit decision list --all` or `orbit.decision` with action `list` and `include_closed: true` for valid request IDs"
                ),
            )
        })?;
        Ok(decision_request_json(&request))
    }

    /// Projection inputs outside the bundle. A different tool registry or
    /// native platform must not reuse a pilot
    /// request's closed state from another runtime. Bump the version when
    /// changing decision folding semantics across binary versions.
    pub(crate) fn decision_projection_key(&self) -> String {
        let mut tools = self.allowlist_known_tool_names();
        tools.sort();
        orbit_common::security::release::sha256_hex(
            json!(["decision-projection-v4", std::env::consts::OS, tools])
                .to_string()
                .as_bytes(),
        )
    }

    pub(crate) fn record_decision_snapshots(&self, records: &[TaskDecisionSnapshot]) {
        if !records.is_empty()
            && let Err(error) = self
                .stores()
                .tasks()
                .record_task_decision_snapshots(records)
        {
            tracing::debug!(%error, "decision snapshots not recorded");
        }
    }

    /// Observational [`Self::open_decisions_json_in`]: resolves pilot audits
    /// and block-triage decisions from already-loaded records and settled
    /// bundles without entering the task-commit boundary.
    pub(crate) fn observe_open_decisions_json_in(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
        comments: &[TaskComment],
        artifacts: &[ArtifactManifestFileV2],
    ) -> Result<Value, OrbitError> {
        self.open_decisions_json_with(task, history, comments, Some(artifacts), true)
    }

    fn scan_decision_requests(
        &self,
        gate: Option<DecisionGate>,
        task_id: Option<&str>,
        include_closed: bool,
        tolerate_corrupt: bool,
    ) -> Result<DecisionRequestListing, OrbitError> {
        let gates: Vec<DecisionGate> = gate.into_iter().collect();
        let scanned =
            self.scan_decision_projections(&gates, task_id, include_closed, tolerate_corrupt)?;
        Ok(DecisionRequestListing {
            requests: scanned
                .requests
                .into_iter()
                .map(|scanned| scanned.request)
                .collect(),
            warnings: scanned.warnings,
        })
    }

    /// Requests in the scope with their history projections, oldest first.
    /// An empty `gates` admits every gate.
    fn scan_decision_projections(
        &self,
        gates: &[DecisionGate],
        task_id: Option<&str>,
        include_closed: bool,
        tolerate_corrupt: bool,
    ) -> Result<ScannedDecisions, OrbitError> {
        let ids: Vec<String> = match task_id {
            Some(task_id) => vec![task_id.to_string()],
            None => self.decision_scan_task_ids()?,
        };
        // Proofs are per partition and cover the whole bundle, including
        // terminal tasks. Only clean, closed projections can skip a read.
        let use_cache = task_id.is_none() && !self.stored().task().held_by_owner();
        let stamps = if use_cache {
            self.task_bundle_stamps(&ids)
        } else {
            Default::default()
        };
        let mut snapshots = if use_cache {
            self.stores()
                .tasks()
                .task_decision_snapshots()
                .unwrap_or_else(|error| {
                    tracing::debug!(%error, "decision snapshots unavailable");
                    Default::default()
                })
        } else {
            Default::default()
        };
        let projection_key = if use_cache {
            self.decision_projection_key()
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
                    && snapshot.requests.iter().all(|request| {
                        request.state != DecisionRequestState::Open
                            && request.gate != DecisionGate::PluginRequest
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
                    let read = self.get_task_decision_requests_for_scan(&id);
                    let (requests, observed_at) = if tolerate_corrupt {
                        let Some(requests) = super::super::listing::task_bundle_scan_result(
                            read,
                            &mut listing.warnings,
                        )?
                        else {
                            continue;
                        };
                        requests
                    } else {
                        read?
                    };
                    let history: Vec<DecisionHistoryProjection> =
                        requests.iter().map(DecisionHistoryProjection::of).collect();
                    if let Some(stamp) = stamp {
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
        self.record_decision_snapshots(&observed);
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
    fn decision_scan_task_ids(&self) -> Result<Vec<String>, OrbitError> {
        if !self.stored().task().held_by_owner() {
            if !self.stored().task().reads_visible() {
                return Ok(Vec::new());
            }
            if let Some(ids) = self.stores().tasks().registered_task_bundle_ids()? {
                return Ok(ids);
            }
        }
        Ok(self
            .list_task_metadata()?
            .into_iter()
            .map(|task| task.id)
            .collect())
    }

    /// One decision request by id, with its effective state, or `None`
    /// when no task in the workspace carries it.
    pub fn get_decision_request(
        &self,
        request_id: &str,
    ) -> Result<Option<DecisionRequest>, OrbitError> {
        if !self.stored().task().held_by_owner() && self.stored().task().reads_visible() {
            let owner = self
                .stores()
                .tasks()
                .decision_request_task_id(request_id)
                .unwrap_or_else(|error| {
                    tracing::debug!(%error, "decision request owner unavailable");
                    None
                });
            if let Some(owner) = owner {
                match self.get_task_decision_requests(&owner) {
                    Ok(requests) => {
                        if let Some(request) = requests
                            .into_iter()
                            .find(|request| request.id == request_id)
                        {
                            return Ok(Some(request));
                        }
                    }
                    Err(OrbitError::NotFound {
                        kind: NotFoundKind::Task,
                        ..
                    }) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        // IDs are opaque hashes. Older bundles or a lost opportunistic
        // cache write need discovery once; subsequent lookups read the owner.
        Ok(self
            .list_decision_requests(None, None, true)?
            .into_iter()
            .find(|request| request.id == request_id))
    }

    /// The task's open decision requests in the compact show form: id,
    /// gate, answer ids and expiry per request.
    pub fn open_decisions_json(&self, task_id: &str) -> Result<Value, OrbitError> {
        Ok(Value::Array(
            self.get_task_decision_requests(task_id)?
                .iter()
                .filter(|request| request.state == DecisionRequestState::Open)
                .map(open_decision_json)
                .collect(),
        ))
    }

    /// [`Self::open_decisions_json`] over records the caller already loaded.
    pub fn open_decisions_json_in(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
        comments: &[TaskComment],
    ) -> Result<Value, OrbitError> {
        self.open_decisions_json_with(task, history, comments, None, false)
    }

    fn open_decisions_json_with(
        &self,
        task: &Task,
        history: &[TaskHistoryEntry],
        comments: &[TaskComment],
        artifacts: Option<&[ArtifactManifestFileV2]>,
        observational: bool,
    ) -> Result<Value, OrbitError> {
        let now = chrono::Utc::now();
        let requests = if observational {
            self.observe_task_decision_requests_in(
                task,
                history,
                comments,
                artifacts.unwrap_or_default(),
                now,
            )?
        } else {
            self.task_decision_requests_in(task, history, comments, now)?
        };
        Ok(Value::Array(
            requests
                .iter()
                .filter(|request| request.state == DecisionRequestState::Open)
                .map(open_decision_json)
                .collect(),
        ))
    }
}

/// JSON for one request as the decision surfaces serve it: the stored
/// record with its effective (derived) state. An answered plugin request
/// also carries its derived `apply_state`, with the plugin's `apply_code`
/// and `apply_summary` once the apply step recorded them.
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
    if let (Some(apply), Some(fields)) = (request.apply(), value.as_object_mut()) {
        fields.insert("apply_state".into(), json!(apply.state.as_str()));
        if let Some(code) = &apply.code {
            fields.insert("apply_code".into(), json!(code));
        }
        if let Some(summary) = &apply.summary {
            fields.insert("apply_summary".into(), json!(summary));
        }
    }
    value
}

/// The compact `open_decisions[]` entry `orbit.task.show` carries: the
/// request id, its gate, the answer ids a surface may offer, expiry, and the
/// decision card: the short `summary`, the `human_action` of a request only a
/// person outside Orbit can resolve, and `options` (each answer's id, label,
/// consequence and whether it is the `recommended` one) so a surface renders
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
                json!({
                    "id": answer.id,
                    "label": answer.label,
                    "consequence": answer.consequence,
                    "risk_tier": answer.risk_tier,
                    "recommended": recommended == Some(answer.id.as_str()),
                })
            })
            .collect::<Vec<_>>(),
        "expires_at": request.expires_at.to_rfc3339(),
    });
    if let Some(summary) = &request.summary {
        entry["summary"] = json!(summary);
    }
    if let Some(action) = &request.human_action {
        entry["human_action"] = json!(action);
    }
    if let Some(topic) = &request.topic {
        entry["topic"] = json!(topic);
    }
    entry
}

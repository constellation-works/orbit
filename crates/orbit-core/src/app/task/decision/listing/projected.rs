use orbit_common::OrbitError;
use orbit_types::task::{DecisionHistoryProjection, DecisionRequestState};
use serde_json::{Value, json};

use super::json::{board_decision_json, decision_request_json};
use super::plan::{
    DEFAULT_CLOSED_DECISION_LIMIT, DecisionListPlan, DecisionListProfile, DecisionListProjection,
    DecisionListQuery,
};
use super::scan::{DecisionScan, ScanPopulation, scan_decision_projections};
use crate::runtime::Run;

/// One page of decision requests matching a text query, for search.
#[derive(Debug, Default)]
pub(crate) struct DecisionHistoryMatches {
    /// The newest matches first, at most the requested count.
    pub(crate) matches: Vec<DecisionHistoryProjection>,
    /// Per-task bundle corruption and unreadable pilot evidence encountered
    /// during the scan.
    pub(crate) warnings: Vec<String>,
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
/// reads and matches stored text only, so it makes no Git or forge read, and
/// reports unreadable tasks in `warnings`.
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
            derive: false,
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

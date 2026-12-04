use orbit_types::task::DecisionHistoryProjection;

use crate::app::task::DecisionHistoryMatches;

use super::GlobalSearchHit;

/// Decision hits for `query`, newest first, and the notes a partial scan
/// owes the caller.
///
/// A scan of the closed-request projections the decision listing reads:
/// no index rows, no write and no history entry. A request carries no tags
/// and no path, so the caller skips this branch when either filter is set.
pub(super) fn decision_branch(
    found: DecisionHistoryMatches,
    query: &str,
) -> (Vec<GlobalSearchHit>, Option<String>) {
    let note = (!found.warnings.is_empty()).then(|| {
        format!(
            "decision search is partial: {} task bundle(s) could not be read",
            found.warnings.len()
        )
    });
    let hits = found
        .matches
        .iter()
        .map(|projection| decision_hit(projection, query))
        .collect();
    (hits, note)
}

fn decision_hit(projection: &DecisionHistoryProjection, query: &str) -> GlobalSearchHit {
    let row = &projection.row;
    let mut summary = format!("task {}", row.task_id);
    if let Some(answer) = &row.answer {
        summary.push_str(&format!("; chose {}", answer.label));
    }
    if let Some(answered_at) = row.answered_at {
        summary.push_str(&format!("; answered {}", answered_at.format("%Y-%m-%d")));
    }
    GlobalSearchHit {
        kind: "decision".to_string(),
        source: "lexical".to_string(),
        id: Some(row.id.clone()),
        canonical_id: None,
        path: None,
        title: Some(
            row.summary
                .clone()
                .unwrap_or_else(|| format!("{} request", row.gate.as_str())),
        ),
        summary: Some(summary),
        status: Some(row.state.as_str().to_string()),
        best_field: None,
        snippet: projection.snippet(query),
        score: None,
        score_breakdown: None,
        matched_by: None,
        workspace: None,
        record: None,
    }
}

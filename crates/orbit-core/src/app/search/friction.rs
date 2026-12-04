use orbit_common::OrbitError;
use orbit_store::contract::FrictionListFilter;

use crate::OrbitRuntime;

use super::filter::SearchStatusFilters;
use super::{GlobalSearchHit, GlobalSearchParams};

/// Friction hits the filters admit, and whether more matched than
/// `limit`. A listing spans every status unless a `friction:` status
/// narrows it and carries each full record; a query defaults to open
/// records unless `all` widens it.
/// Read bounded store pages and stop after one extra matching record;
/// tag filtering may need more pages, but never retains the whole corpus.
pub(super) fn friction_branch(
    rt: &OrbitRuntime,
    params: &GlobalSearchParams,
    status_filters: &SearchStatusFilters,
    query: Option<&str>,
    tag_filter: &[String],
    limit: usize,
) -> Result<(Vec<GlobalSearchHit>, bool), OrbitError> {
    let listing = params.is_friction_listing();
    let status = status_filters
        .friction
        .or((!params.all && !listing).then_some(orbit_types::record::FrictionStatus::Open));
    let store = crate::runtime::stored::friction::store_for(rt)?;
    let mut filter = FrictionListFilter {
        statuses: status.into_iter().collect(),
        q: query.map(str::to_string),
        limit: Some(limit + 1),
        ..FrictionListFilter::default()
    };
    let mut hits = Vec::new();
    loop {
        let records = store.list(&filter)?;
        let page_len = records.len();
        let ids = records
            .iter()
            .map(|stored| stored.record.id.as_str())
            .collect::<Vec<_>>();
        let mut canonical = store.canonical_ids(&ids)?;
        for stored in records {
            if !tag_filter.iter().all(|needle| {
                stored
                    .record
                    .tags
                    .iter()
                    .any(|candidate| candidate.eq_ignore_ascii_case(needle))
            }) {
                continue;
            }
            if hits.len() == limit {
                return Ok((hits, true));
            }
            let record = stored.record;
            let canonical_id = canonical.remove(&record.id);
            let title = orbit_common::governance::friction::effective_title(
                record.title.as_deref(),
                &record.body,
                &record.id,
            );
            let full = if listing {
                let mut value = serde_json::to_value(&record).map_err(|error| {
                    OrbitError::Store(format!("serialize friction record: {error}"))
                })?;
                value["title"] = serde_json::json!(title);
                value["canonical_id"] = serde_json::json!(canonical_id);
                Some(value)
            } else {
                None
            };
            hits.push(GlobalSearchHit {
                kind: "friction".to_string(),
                source: "lexical".to_string(),
                id: Some(record.id.clone()),
                canonical_id,
                path: None,
                title: Some(title),
                summary: None,
                status: Some(record.status.as_str().to_string()),
                best_field: None,
                snippet: Some(record.body),
                score: None,
                score_breakdown: None,
                matched_by: None,
                workspace: None,
                record: full,
            });
        }
        if page_len < limit + 1 {
            return Ok((hits, false));
        }
        filter.offset += page_len;
    }
}

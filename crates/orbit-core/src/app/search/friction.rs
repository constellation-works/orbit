use orbit_common::OrbitError;
use orbit_common::text::unicode_lower;
use orbit_store::contract::FrictionListFilter;
use orbit_types::record::FrictionStatus;

use super::GlobalSearchHit;
use super::candidate::BranchContext;
use super::filter::{ExcludeTags, friction_hidden_statuses};
use crate::runtime::Stored;
use crate::runtime::stored::friction::store_for;
use crate::unit::friction::ReadScope;
use crate::unit::friction::render_applicability;
use crate::unit::friction::workspace_names;

/// Friction hits the filters admit, and whether more matched than
/// `limit`. A listing spans every status unless a `friction:` status
/// narrows it and carries each full record; a query defaults to open
/// records unless `all` widens it.
/// Read bounded store pages and stop after one extra matching record;
/// tag filtering may need more pages, but never retains the whole corpus.
pub(super) fn friction_branch(
    rt: &Stored,
    ctx: BranchContext<'_>,
    scope: Option<(&ReadScope, usize)>,
) -> Result<(Vec<GlobalSearchHit>, bool), OrbitError> {
    friction_branch_for_statuses(rt, ctx, scope, None)
}

/// Whether at least one friction record outside the default `open` status
/// matches the query, tags, exclusions and scope of `ctx`.
pub(super) fn friction_has_hidden_match(
    rt: &Stored,
    ctx: BranchContext<'_>,
    scope: Option<(&ReadScope, usize)>,
) -> Result<bool, OrbitError> {
    let probe = BranchContext { limit: 1, ..ctx };
    let (hits, _) =
        friction_branch_for_statuses(rt, probe, scope, Some(friction_hidden_statuses()))?;
    Ok(!hits.is_empty())
}

fn friction_branch_for_statuses(
    rt: &Stored,
    ctx: BranchContext<'_>,
    scope: Option<(&ReadScope, usize)>,
    status_override: Option<&[FrictionStatus]>,
) -> Result<(Vec<GlobalSearchHit>, bool), OrbitError> {
    let BranchContext {
        params,
        status_filters,
        query,
        exclusion,
        limit,
        ..
    } = ctx;
    // Friction tags keep the case they were stored with, so a `tag` needle is
    // taken as typed and folded per character, as the store folds stored tags.
    let tags: Vec<String> = params
        .tags
        .iter()
        .map(|tag| tag.trim())
        .filter(|tag| !tag.is_empty())
        .map(str::to_string)
        .collect();
    let folded: Vec<String> = tags.iter().map(|tag| unicode_lower(tag)).collect();
    let listing = status_override.is_none() && params.is_friction_listing();
    let statuses = match status_override {
        Some(statuses) => statuses.to_vec(),
        None => status_filters
            .friction
            .or((!params.all && !listing).then_some(FrictionStatus::Open))
            .into_iter()
            .collect(),
    };
    let mut filter = FrictionListFilter {
        statuses,
        q: query.map(str::to_string),
        limit: Some(limit + 1),
        ..FrictionListFilter::default()
    };
    if let Some((scope, offset)) = scope {
        filter.offset = offset;
        return shared_hits(rt, scope, filter, &tags, exclusion, listing, limit);
    }
    let store = store_for(rt)?;
    let mut hits = Vec::new();
    let mut names = None;
    loop {
        let records = store.list(&filter)?;
        let page_len = records.len();
        let ids = records
            .iter()
            .map(|stored| stored.record.id.as_str())
            .collect::<Vec<_>>();
        let mut canonical = store.canonical_ids(&ids)?;
        for stored in records {
            if !folded.iter().all(|needle| {
                stored
                    .record
                    .tags
                    .iter()
                    .any(|candidate| unicode_lower(candidate) == *needle)
            }) || exclusion.excludes(&stored.record.tags)
            {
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
                if !stored.applicable_workspace_ids.is_empty() {
                    let names = names.get_or_insert_with(|| workspace_names(rt));
                    render_applicability(&mut value, &stored.applicable_workspace_ids, names);
                }
                Some(value)
            } else {
                None
            };
            hits.push(GlobalSearchHit {
                kind: "friction".to_string(),
                source: "lexical".to_string(),
                id: Some(record.id.clone()),
                canonical_id,
                title: Some(title),
                summary: None,
                status: Some(record.status.as_str().to_string()),
                snippet: Some(record.body),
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

fn shared_hits(
    rt: &crate::runtime::Stored,
    scope: &ReadScope,
    page: FrictionListFilter,
    tags: &[String],
    exclusion: &ExcludeTags,
    listing: bool,
    limit: usize,
) -> Result<(Vec<GlobalSearchHit>, bool), OrbitError> {
    use super::model::HitWorkspace;
    use crate::unit::friction::{shared_record_json, workspace_names};
    let rows = rt.sqlite_store()?.read()?.friction().list_visible(
        &scope.partitions(),
        &orbit_store::contract::FrictionReadFilter {
            page,
            applicable_workspace_id: scope.applies_to.clone(),
            tags: tags.to_vec(),
            exclude_tags: exclusion.exact().to_vec(),
            exclude_tag_namespaces: exclusion.namespaces().to_vec(),
        },
    )?;
    let truncated = rows.len() > limit;
    let names = if listing {
        workspace_names(rt)
    } else {
        Default::default()
    };
    let hits = rows
        .into_iter()
        .take(limit)
        .map(|row| {
            let origin = scope
                .origins
                .get(&row.workspace_id)
                .and_then(Option::as_ref);
            let workspace = HitWorkspace {
                workspace_id: row.workspace_id.clone(),
                name: origin
                    .map(|target| target.name.clone())
                    .unwrap_or_else(|| rt.base().workspace_label()),
                repo_root: origin
                    .map(|target| target.repo_root.as_path())
                    .unwrap_or(&rt.base().paths().repo_root)
                    .to_string_lossy()
                    .into_owned(),
            };
            let source = &row.stored.record;
            let title = orbit_common::governance::friction::effective_title(
                source.title.as_deref(),
                &source.body,
                &source.id,
            );
            let mut hit = GlobalSearchHit {
                kind: "friction".to_string(),
                source: "lexical".to_string(),
                id: Some(source.id.clone()),
                canonical_id: row.canonical_id.clone(),
                title: Some(title),
                summary: None,
                status: Some(source.status.as_str().to_string()),
                snippet: Some(source.body.clone()),
                matched_by: None,
                workspace: Some(workspace),
                record: None,
            };
            if listing {
                hit.record = Some(shared_record_json(row, &scope.origins, &names)?);
            }
            Ok(hit)
        })
        .collect::<Result<Vec<_>, OrbitError>>()?;
    Ok((hits, truncated))
}

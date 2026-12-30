//! Task relation validation against the coordinator registry: target
//! existence, cross-workspace dangling targets, and cycle detection for
//! replacement sets.

use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{
    CYCLIC_RELATION_TYPES, TaskEnvelopeV2, TaskRelation, TaskRelationEdge, TaskRelationType,
    is_valid_orb_task_id, task_id_prefix, validate_orb_task_id, validate_task_relations_for_source,
    validate_task_relations_for_sources,
};
use rusqlite::{Connection, params, params_from_iter};
use std::collections::{BTreeMap, BTreeSet};

use super::allocator::{
    active_task_prefix, known_task_prefixes, registered_task_ids, task_prefix_is_registered,
};
use super::partition_id::validate_partition_id;
use super::queries::workspace_by_id;
use super::store::TaskRegistryStore;
use crate::contract::DanglingRelationTarget;

// Keep each walk below SQLite's older 999-variable limit. The seed set can
// span many statements without losing paths: each walk is transitive, and the
// caller validates against the union of all returned edges.
const CYCLE_WALK_SEED_BATCH_SIZE: usize = 400;

impl TaskRegistryStore {
    /// Validate task relations against every workspace in the coordination
    /// registry without mutating allocator, bundle, or index state.
    pub fn validate_task_relations(
        &self,
        partition_id: &str,
        source_task_id: &str,
        relations: &[TaskRelation],
    ) -> Result<(), OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        validate_orb_task_id(source_task_id)?;
        let conn = self.read()?;
        validate_relations_in_registry(
            &conn,
            &partition_id,
            source_task_id,
            relations,
            &[source_task_id.to_string()],
            &[],
        )
    }

    /// Preflight relation targets for a task whose globally allocated source ID
    /// does not exist yet. This runs before allocation so a missing target
    /// cannot consume an ID or write a partial bundle.
    pub fn validate_new_task_relation_targets(
        &self,
        partition_id: &str,
        relations: &[TaskRelation],
    ) -> Result<(), OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        let conn = self.read()?;
        validate_relation_targets_exist(&conn, &partition_id, None, relations)
    }

    /// The relation edges `envelopes` name whose target is a task id under a
    /// locally known prefix that no registered bundle resolves (ORB-10305).
    /// Task writes, import and restore refuse such an edge; an index rebuild
    /// indexes one that is already on disk as written.
    ///
    /// The envelopes are the authority, not the generated relation rows: an
    /// edge whose row is missing or stale is reported with `indexed: false`
    /// rather than hidden. Friction/ADR
    /// targets and foreign-prefix task references stay allowed to dangle and
    /// are never reported.
    pub fn unresolved_relation_targets(
        &self,
        partition_id: &str,
        envelopes: &[TaskEnvelopeV2],
    ) -> Result<Vec<DanglingRelationTarget>, OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        let conn = self.read()?;
        let unresolved = unresolved_relation_edges(&conn, envelopes)?;
        if unresolved.is_empty() {
            return Ok(Vec::new());
        }
        let mut indexed = conn
            .prepare_cached(
                "SELECT 1 FROM task_bundle_relations
                 WHERE source_task_id = ?1 AND relation_type = ?2 AND target_task_id = ?3",
            )
            .map_err(sqlite_store_error)?;
        unresolved
            .into_iter()
            .map(|edge| {
                let relation_type = relation_type_name(edge.relation_type);
                let indexed = indexed
                    .exists(params![edge.source, relation_type, edge.target])
                    .map_err(sqlite_store_error)?;
                Ok(DanglingRelationTarget {
                    partition_id: partition_id.clone(),
                    source_task_id: edge.source,
                    relation_type: relation_type.to_string(),
                    target_task_id: edge.target,
                    indexed,
                })
            })
            .collect()
    }

    /// Task IDs whose generated relation rows target `target_task_id`,
    /// in ascending order across registered workspaces. An incomplete
    /// projection can omit edges that are present in canonical bundles.
    pub fn relation_sources_for_target(
        &self,
        relation_type: TaskRelationType,
        target_task_id: &str,
    ) -> Result<Vec<String>, OrbitError> {
        validate_orb_task_id(target_task_id)?;
        let conn = self.read()?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT source_task_id
                 FROM task_bundle_relations
                 WHERE relation_type = ?1 AND target_task_id = ?2
                 ORDER BY source_task_id ASC",
            )
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(
                params![relation_type_name(relation_type), target_task_id],
                |row| row.get::<_, String>(0),
            )
            .map_err(sqlite_store_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)
    }

    /// Reject a known-prefix relation target that neither the registry nor
    /// `accepted_ids` resolves.
    ///
    /// Import calls this after conflict selection and id remapping, and
    /// publication restore after collision checks, each before it registers or
    /// writes anything: the index rebuild that follows accepts a missing
    /// target. `accepted_ids` are the final ids that will land, so a target in
    /// that set resolves even though it is not registered yet. A prefix of one
    /// of those ids counts as known, because it is once the binding exists. A
    /// prefix this registry has never issued and that the operation will not
    /// register stays foreign and may dangle.
    pub(crate) fn reject_unresolved_landing_relations(
        &self,
        partition_id: &str,
        envelopes: &[TaskEnvelopeV2],
        accepted_ids: &BTreeSet<String>,
    ) -> Result<(), OrbitError> {
        validate_partition_id(partition_id)?;
        let conn = self.read()?;
        let mut landing_prefixes = BTreeSet::new();
        for id in accepted_ids {
            if let Some(prefix) = task_id_prefix(id) {
                landing_prefixes.insert(prefix.to_string());
            }
        }
        for envelope in envelopes {
            if let Some(prefix) = task_id_prefix(&envelope.id) {
                landing_prefixes.insert(prefix.to_string());
            }
        }
        let known = known_task_prefixes(&conn)?;
        let mut candidates = BTreeSet::new();
        for envelope in envelopes {
            for relation in &envelope.relations {
                if is_valid_orb_task_id(&relation.target)
                    && relation.target != envelope.id
                    && !accepted_ids.contains(&relation.target)
                {
                    candidates.insert(relation.target.clone());
                }
            }
        }
        if candidates.is_empty() {
            return Ok(());
        }
        let registered = registered_task_ids(&conn, &candidates)?;
        for envelope in envelopes {
            for relation in &envelope.relations {
                if !candidates.contains(&relation.target) || registered.contains(&relation.target) {
                    continue;
                }
                let Some(prefix) = task_id_prefix(&relation.target) else {
                    continue;
                };
                if !known.contains(prefix) && !landing_prefixes.contains(prefix) {
                    continue;
                }
                return Err(unknown_relation_target(
                    Some(envelope.id.as_str()),
                    relation.relation_type,
                    relation.target.as_str(),
                ));
            }
        }
        Ok(())
    }

    pub fn indexed_relation_targets(
        &self,
        partition_id: &str,
        source_task_id: &str,
        relation_type: TaskRelationType,
    ) -> Result<Vec<String>, OrbitError> {
        let partition_id = validate_partition_id(partition_id)?;
        validate_orb_task_id(source_task_id)?;
        let conn = self.read()?;
        let mut stmt = conn
            .prepare_cached(
                "SELECT target_task_id FROM task_bundle_relations
                 WHERE workspace_id = ?1 AND source_task_id = ?2 AND relation_type = ?3
                 ORDER BY target_task_id ASC",
            )
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(
                params![
                    partition_id,
                    source_task_id,
                    relation_type_name(relation_type)
                ],
                |row| row.get::<_, String>(0),
            )
            .map_err(sqlite_store_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(sqlite_store_error)
    }
}

fn task_relation_edges(envelope: &TaskEnvelopeV2) -> Vec<TaskRelationEdge> {
    envelope
        .relations
        .iter()
        .filter(|relation| is_valid_orb_task_id(&relation.target))
        .map(|relation| TaskRelationEdge {
            source: envelope.id.clone(),
            relation_type: relation.relation_type,
            target: relation.target.clone(),
        })
        .collect()
}

/// Refuse a replacement set that would close a relation cycle, checking it as a
/// unit: its members' currently indexed edges are ignored in favour of the edges
/// it is about to write, whatever order the rows land in.
///
/// A target that is not registered is accepted and indexed as written. Refusing
/// it here would leave the whole workspace without an index; writes, import and
/// restore refuse it before it reaches a bundle.
///
/// `superseded` names tasks whose indexed edges a later write of the same
/// rebuild replaces. Those edges are ignored, so they cannot close a cycle that
/// the finished rebuild does not hold; that later write is checked in turn.
pub(super) fn validate_replacement_relations(
    conn: &Connection,
    partition_id: &str,
    envelopes: &[&TaskEnvelopeV2],
    superseded: &BTreeSet<&str>,
) -> Result<(), OrbitError> {
    if envelopes.is_empty() {
        return Ok(());
    }
    if workspace_by_id(conn, partition_id)?.is_none() {
        return Err(OrbitError::not_found(
            NotFoundKind::Workspace,
            partition_id.to_string(),
        ));
    }

    let replacement_edges = envelopes
        .iter()
        .flat_map(|envelope| task_relation_edges(envelope))
        .collect::<Vec<_>>();
    let replacement_sources = envelopes
        .iter()
        .map(|envelope| envelope.id.as_str())
        .collect::<BTreeSet<_>>();

    let seeds = cycle_walk_seeds(&[], &replacement_edges);
    let mut validation_edges = reachable_cycle_family_edges(conn, &seeds)?
        .into_iter()
        .filter(|edge| {
            !replacement_sources.contains(edge.source.as_str())
                && !superseded.contains(edge.source.as_str())
                && is_valid_orb_task_id(&edge.target)
        })
        .collect::<Vec<_>>();
    validation_edges.extend(replacement_edges);

    let sources = envelopes
        .iter()
        .map(|envelope| (envelope.id.as_str(), envelope.relations.as_slice()))
        .collect::<Vec<_>>();
    validate_task_relations_for_sources(&sources, &validation_edges).map_err(Into::into)
}

/// Every edge in `envelopes` whose task target is not registered, in
/// envelope and relation order. One primary-key query resolves every
/// target; the materialized prefix set is read only when that query left
/// some unresolved. A self-reference is the source's own row, and a target
/// under a prefix this registry never issued is a foreign id, not a
/// dangling edge.
fn unresolved_relation_edges(
    conn: &Connection,
    envelopes: &[TaskEnvelopeV2],
) -> Result<Vec<TaskRelationEdge>, OrbitError> {
    let candidates = envelopes
        .iter()
        .flat_map(|envelope| {
            envelope
                .relations
                .iter()
                .filter(|relation| {
                    is_valid_orb_task_id(&relation.target) && relation.target != envelope.id
                })
                .map(|relation| relation.target.clone())
        })
        .collect::<BTreeSet<_>>();
    if candidates.is_empty() {
        return Ok(Vec::new());
    }

    let registered = registered_task_ids(conn, &candidates)?;
    if registered.len() == candidates.len() {
        return Ok(Vec::new());
    }
    let known_prefixes = known_task_prefixes(conn)?;
    let mut unresolved = Vec::new();
    for envelope in envelopes {
        for relation in &envelope.relations {
            if !candidates.contains(&relation.target) || registered.contains(&relation.target) {
                continue;
            }
            let Some(prefix) = task_id_prefix(&relation.target) else {
                continue;
            };
            if !known_prefixes.contains(prefix) {
                continue;
            }
            unresolved.push(TaskRelationEdge {
                source: envelope.id.clone(),
                relation_type: relation.relation_type,
                target: relation.target.clone(),
            });
        }
    }
    Ok(unresolved)
}

fn validate_relations_in_registry(
    conn: &Connection,
    source_workspace_id: &str,
    source_task_id: &str,
    relations: &[TaskRelation],
    replaced_sources: &[String],
    replacement_edges: &[TaskRelationEdge],
) -> Result<(), OrbitError> {
    validate_relation_targets_exist(conn, source_workspace_id, Some(source_task_id), relations)?;

    let replaced_sources = replaced_sources.iter().collect::<BTreeSet<_>>();
    let seeds = cycle_walk_seeds(relations, replacement_edges);
    let mut existing_edges = reachable_cycle_family_edges(conn, &seeds)?
        .into_iter()
        .filter(|edge| {
            !replaced_sources.contains(&edge.source) && is_valid_orb_task_id(&edge.target)
        })
        .collect::<Vec<_>>();
    existing_edges.extend(
        replacement_edges
            .iter()
            .filter(|edge| edge.source != source_task_id)
            .cloned(),
    );
    validate_task_relations_for_source(source_task_id, relations, &existing_edges)
        .map_err(Into::into)
}

/// Where the cycle check can start walking, and therefore what the registry
/// subgraph must be closed over.
///
/// The validator only probes reachability forward from a new relation's
/// target, so those targets are the primary seeds. A replacement edge is not
/// in the registry yet, so any path crossing one resumes at its target —
/// seeding those as well keeps the fetched subgraph closed over the batch's
/// own unwritten edges. Only cycle-family targets matter; the other relation
/// types are queryable metadata the walk never follows.
fn cycle_walk_seeds(
    relations: &[TaskRelation],
    replacement_edges: &[TaskRelationEdge],
) -> BTreeSet<String> {
    let relation_targets = relations
        .iter()
        .filter(|relation| CYCLIC_RELATION_TYPES.contains(&relation.relation_type))
        .map(|relation| relation.target.clone());
    let replacement_targets = replacement_edges
        .iter()
        .filter(|edge| CYCLIC_RELATION_TYPES.contains(&edge.relation_type))
        .map(|edge| edge.target.clone());
    relation_targets
        .chain(replacement_targets)
        .filter(|target| is_valid_orb_task_id(target))
        .collect()
}

/// The subgraph walk from [`reachable_cycle_family_edges`], as SQL over
/// `seed_count` bound seed ids. Both of its joins have to resolve as index
/// searches.
fn reachable_cycle_family_sql(seed_count: usize) -> String {
    let seed_rows = (1..=seed_count)
        .map(|index| format!("(?{index})"))
        .collect::<Vec<_>>()
        .join(", ");
    let families = CYCLIC_RELATION_TYPES
        .iter()
        .map(|relation_type| format!("'{}'", relation_type_name(*relation_type)))
        .collect::<Vec<_>>()
        .join(", ");
    // `UNION` (not `UNION ALL`) is what terminates the walk on an existing
    // cycle: the registry is not guaranteed acyclic from this query's side.
    //
    // The collecting select uses `CROSS JOIN` purely to pin the join order.
    // SQLite has no cardinality estimate for a recursive CTE, and its choice
    // here is not stable: with a plain join the same statement plans as a
    // `SEARCH` against this registry's schema but as a full `SCAN` of
    // `task_bundle_relations` against a reduced one. A scan is exactly the
    // cost this query exists to avoid, so the order is not left to the
    // planner.
    format!(
        "WITH RECURSIVE reachable(task_id) AS (
             VALUES {seed_rows}
             UNION
             SELECT edge.target_task_id
             FROM task_bundle_relations AS edge
             JOIN reachable ON edge.source_task_id = reachable.task_id
             WHERE edge.relation_type IN ({families})
         )
         SELECT edge.source_task_id, edge.relation_type, edge.target_task_id
         FROM reachable
         CROSS JOIN task_bundle_relations AS edge
             ON edge.source_task_id = reachable.task_id
         WHERE edge.relation_type IN ({families})
         ORDER BY edge.source_task_id, edge.relation_type, edge.target_task_id"
    )
}

/// The cycle-family edges forward-reachable from `seeds`, as one recursive
/// walk of the registry's relation rows.
///
/// This is exactly the subgraph the cycle check can observe, so fetching the
/// whole `task_bundle_relations` table on every task write only ever bought
/// rows the validator would ignore. The walk deliberately crosses workspace
/// boundaries — a relation may target a task in another workspace, and a cycle
/// through one is still a cycle — so it cannot be narrowed to a
/// `workspace_id = ?` filter.
///
/// Rows belonging to a replaced source are filtered by the caller rather than
/// here: traversing through a stale edge can only over-collect real edges, and
/// an over-collected edge whose only link into the graph was that stale edge
/// is unreachable from the seeds and cannot change the verdict.
fn reachable_cycle_family_edges(
    conn: &Connection,
    seeds: &BTreeSet<String>,
) -> Result<Vec<TaskRelationEdge>, OrbitError> {
    if seeds.is_empty() {
        return Ok(Vec::new());
    }
    let mut edges = Vec::new();
    let seed_ids = seeds.iter().collect::<Vec<_>>();
    for batch in seed_ids.chunks(CYCLE_WALK_SEED_BATCH_SIZE) {
        let mut stmt = conn
            .prepare(&reachable_cycle_family_sql(batch.len()))
            .map_err(sqlite_store_error)?;
        let rows = stmt
            .query_map(params_from_iter(batch.iter()), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(sqlite_store_error)?;
        for row in rows {
            let (source, relation_type, target) = row.map_err(sqlite_store_error)?;
            edges.push(TaskRelationEdge {
                source,
                relation_type: parse_relation_type_name(&relation_type)
                    .map_err(OrbitError::Store)?,
                target,
            });
        }
    }
    edges.sort_by(|a, b| {
        (&a.source, a.relation_type, &a.target).cmp(&(&b.source, b.relation_type, &b.target))
    });
    edges.dedup();
    Ok(edges)
}

fn validate_relation_targets_exist(
    conn: &Connection,
    source_workspace_id: &str,
    source_task_id: Option<&str>,
    relations: &[TaskRelation],
) -> Result<(), OrbitError> {
    if workspace_by_id(conn, source_workspace_id)?.is_none() {
        return Err(OrbitError::not_found(
            NotFoundKind::Workspace,
            source_workspace_id.to_string(),
        ));
    }
    let candidates = relations
        .iter()
        .filter(|relation| {
            is_valid_orb_task_id(&relation.target)
                && source_task_id != Some(relation.target.as_str())
        })
        .map(|relation| relation.target.clone())
        .collect::<BTreeSet<_>>();
    if candidates.is_empty() {
        return Ok(());
    }

    let registered = registered_task_ids(conn, &candidates)?;
    let active_prefix = active_task_prefix(conn)?;
    let mut probed: BTreeMap<&str, bool> = BTreeMap::new();
    for relation in relations {
        if !candidates.contains(&relation.target) || registered.contains(&relation.target) {
            continue;
        }
        let Some(prefix) = task_id_prefix(&relation.target) else {
            continue;
        };
        // An unresolvable target under a prefix this registry has never issued
        // is a foreign id, not a dangling edge; only a known prefix means the
        // task should have been here.
        let known = if prefix == active_prefix {
            true
        } else {
            match probed.get(prefix) {
                Some(known) => *known,
                None => {
                    let known = task_prefix_is_registered(conn, prefix)?;
                    probed.insert(prefix, known);
                    known
                }
            }
        };
        if !known {
            continue;
        }
        return Err(unknown_relation_target(
            source_task_id,
            relation.relation_type,
            relation.target.as_str(),
        ));
    }
    Ok(())
}

fn unknown_relation_target(
    source: Option<&str>,
    relation_type: TaskRelationType,
    target: &str,
) -> OrbitError {
    let guidance = match source {
        Some(source) => format!(
            " ({} {} -> '{}'). Check the ID, create the task first, or remove the relation.",
            source,
            relation_type_name(relation_type),
            target
        ),
        None => format!(
            " ({} -> '{}'). Check the ID, create the task first, or remove the relation.",
            relation_type_name(relation_type),
            target
        ),
    };
    OrbitError::not_found_with_guidance(NotFoundKind::Task, target, guidance)
}

pub(super) fn relation_type_name(relation_type: TaskRelationType) -> &'static str {
    match relation_type {
        TaskRelationType::BlockedBy => "blocked_by",
        TaskRelationType::ChildOf => "child_of",
        TaskRelationType::SpawnedFrom => "spawned_from",
        TaskRelationType::RegressionFrom => "regression_from",
        TaskRelationType::Supersedes => "supersedes",
        TaskRelationType::RelatedTo => "related_to",
        TaskRelationType::CoveredBy => "covered_by",
        TaskRelationType::Produces => "produces",
        TaskRelationType::Resolves => "resolves",
    }
}

pub(super) fn parse_relation_type_name(raw: &str) -> Result<TaskRelationType, String> {
    match raw {
        "blocked_by" => Ok(TaskRelationType::BlockedBy),
        "child_of" => Ok(TaskRelationType::ChildOf),
        "spawned_from" => Ok(TaskRelationType::SpawnedFrom),
        "regression_from" => Ok(TaskRelationType::RegressionFrom),
        "supersedes" => Ok(TaskRelationType::Supersedes),
        "related_to" => Ok(TaskRelationType::RelatedTo),
        "covered_by" => Ok(TaskRelationType::CoveredBy),
        "produces" => Ok(TaskRelationType::Produces),
        "resolves" => Ok(TaskRelationType::Resolves),
        other => Err(format!("unknown task relation type '{other}'")),
    }
}

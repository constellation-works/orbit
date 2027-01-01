use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use crate::identity::{OrbitId, is_valid_adr_id, is_valid_friction_id};
use crate::task::{
    CrewSource, ExternalRef, RegressionClassification, TaskComplexity, TaskError, TaskPriority,
    TaskStatus, TaskType,
};

pub const TASK_ARTIFACT_SCHEMA_VERSION: u32 = 1;

/// Maximum representable allocator value, no longer the five-digit boundary.
pub const ORB_TASK_ID_MAX: u32 = u32::MAX;

pub const TASK_ENVELOPE_FILE_NAME: &str = "task.yaml";

pub const TASK_DESCRIPTION_FILE_NAME: &str = "description.md";

pub const TASK_ACCEPTANCE_FILE_NAME: &str = "acceptance.md";

pub const TASK_PLAN_FILE_NAME: &str = "plan.md";

pub const TASK_EXECUTION_SUMMARY_FILE_NAME: &str = "execution-summary.md";

pub const TASK_EVENTS_FILE_NAME: &str = "events.jsonl";

pub const TASK_COMMENTS_FILE_NAME: &str = "comments.jsonl";

pub const TASK_ARTIFACTS_DIR_NAME: &str = "artifacts";

pub const TASK_ARTIFACT_MANIFEST_FILE_NAME: &str = "manifest.yaml";

pub const TASK_ARTIFACT_FILES_DIR_NAME: &str = "files";

/// The relation types whose edges form a reachability family, and can
/// therefore close a cycle.
///
/// A caller that pre-filters stored edges before handing them to
/// [`validate_task_relations_for_source`] — rather than passing the whole
/// graph — must filter on this list. Anything it omits is metadata the cycle
/// check never walks, so dropping it cannot change the verdict. This list
/// must agree with `cyclic_relation_family` to avoid admitting a cycle.
pub const CYCLIC_RELATION_TYPES: &[TaskRelationType] =
    &[TaskRelationType::BlockedBy, TaskRelationType::ChildOf];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TaskEnvelopeV2 {
    pub schema_version: u32,
    pub id: OrbitId,
    pub title: String,
    pub status: TaskStatus,
    #[serde(rename = "type")]
    pub task_type: TaskType,
    pub priority: TaskPriority,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complexity: Option<TaskComplexity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub job_run_id: Option<String>,
    /// Permanent read alias [ORB-12725, ORB-18313]: `job_run_host`; see
    /// [`crate::task::Task::job_run_machine`].
    #[serde(
        default,
        alias = "job_run_host",
        skip_serializing_if = "Option::is_none"
    )]
    pub job_run_machine: Option<crate::task::ExecutionLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew: Option<String>,
    /// Assignment provenance; see [`CrewSource`]. Absent on legacy records;
    /// assignment history can recover it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew_source: Option<CrewSource>,
    /// Named crew responsible for task orchestration, distinct from execution crew.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator: Option<String>,
    /// Orchestrator's model, recorded once when the task was created with an
    /// orchestrator; absent on legacy records and tasks without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_model: Option<String>,
    /// Which rule supplied `orchestrator_model`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub orchestrator_model_source: Option<crate::task::OrchestratorModelSource>,
    /// Why the task was filed; absent on legacy and unstated filings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<crate::task::TaskOrigin>,
    /// Stable rule-result fingerprint this task owns, written by the
    /// rule-findings filer at filing; absent on every other task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<TaskRelation>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Exact canonical tool names added to the selected agent activity.
    #[serde(
        default,
        deserialize_with = "crate::task::deserialize_required_tools",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub required_tools: Vec<String>,
    /// Operator-granted tools; see [`crate::task::Task::granted_tools`].
    #[serde(
        default,
        deserialize_with = "crate::task::deserialize_required_tools",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub granted_tools: Vec<String>,
    /// Capability labels a host must all carry to run the task (normalized).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires_labels: Vec<String>,
    /// Scheduled start; see [`crate::task::Task::not_before`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub not_before: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub external_refs: Vec<ExternalRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// Creator's full model id, recorded once at creation; see
    /// [`crate::task::Task::created_by_model`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planned_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub implemented_by: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Envelope revision last confirmed by a writer maintaining this task's
    /// context creation grant. Carried forward on every maintained write once
    /// a grant record exists, so unrelated writes preserve the fail-closed
    /// revision binding without appending duplicate
    /// `context_creation_authorized` history rows. Absent on tasks without a
    /// grant and on legacy bundles written before this field existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_creation_sealed_at: Option<DateTime<Utc>>,
}

impl TaskEnvelopeV2 {
    pub fn validate(&self) -> Result<(), TaskError> {
        validate_schema_version(self.schema_version, "task envelope")?;
        validate_orb_task_id(&self.id)?;
        if self.title.trim().is_empty() {
            return Err(TaskError::Invalid(
                "task title must not be empty".to_string(),
            ));
        }
        validate_task_relations_for_source(&self.id, &self.relations, &[])
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum TaskRelationType {
    BlockedBy,
    ChildOf,
    SpawnedFrom,
    RegressionFrom,
    Supersedes,
    RelatedTo,
    /// An operator-named task or GitHub PR covering this task's failure.
    CoveredBy,
    Produces,
    Resolves,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TaskRelation {
    #[serde(rename = "type")]
    pub relation_type: TaskRelationType,
    pub target: OrbitId,
    /// Nature and escape classification, accepted only on `regression_from`.
    /// Absent on legacy links and on links filed without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub regression: Option<RegressionClassification>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TaskRelationEdge {
    pub source: OrbitId,
    #[serde(rename = "type")]
    pub relation_type: TaskRelationType,
    pub target: OrbitId,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TaskEventRowV2 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Box<crate::identity::RecordActor>>,
    pub schema_version: u32,
    pub event_id: String,
    pub at: DateTime<Utc>,
    pub by: String,
    #[serde(rename = "type")]
    pub event_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_status: Option<TaskStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_status: Option<TaskStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<super::TaskDecision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<super::TaskWriteSurface>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller: Option<String>,
}

impl TaskEventRowV2 {
    /// Stamp the actor on this write and its surface/caller provenance. Events
    /// by a person keep it, and so do events under a bare fallback label
    /// (`agent`, `workflow`, `human:`): those name nobody, but the write still
    /// arrived through a surface, and the audit trail must keep that.
    pub fn stamp_human_provenance(&mut self, provenance: Option<&super::TaskWriteProvenance>) {
        let Some(provenance) = provenance else {
            return;
        };
        if self.actor.is_none() {
            self.actor.clone_from(&provenance.actor);
        }
        if matches!(
            self.decision,
            Some(super::TaskDecision::DrainApproved { .. })
        ) || !(super::is_human_attributed_task_actor(&self.by)
            || super::is_bare_fallback_actor(&self.by))
        {
            return;
        }
        if self.surface.is_none() {
            self.surface = provenance.surface;
        }
        if self.caller.is_none() {
            self.caller = provenance
                .caller
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned);
        }
    }

    pub fn validate(&self) -> Result<(), TaskError> {
        validate_schema_version(self.schema_version, "task event row")?;
        if self.event_id.trim().is_empty() {
            return Err(TaskError::Invalid(
                "task event id must not be empty".to_string(),
            ));
        }
        if self.by.trim().is_empty() {
            return Err(TaskError::Invalid(
                "task event actor must not be empty".to_string(),
            ));
        }
        if self.event_type.trim().is_empty() {
            return Err(TaskError::Invalid(
                "task event type must not be empty".to_string(),
            ));
        }
        if self
            .caller
            .as_deref()
            .is_some_and(|caller| caller.trim().is_empty())
        {
            return Err(TaskError::Invalid(
                "task event caller must not be empty when present".to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TaskCommentRowV2 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Box<crate::identity::RecordActor>>,
    pub schema_version: u32,
    pub comment_id: String,
    pub at: DateTime<Utc>,
    pub by: String,
    pub body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

impl TaskCommentRowV2 {
    pub fn validate(&self) -> Result<(), TaskError> {
        validate_schema_version(self.schema_version, "task comment row")?;
        if self.comment_id.trim().is_empty() {
            return Err(TaskError::Invalid(
                "task comment id must not be empty".to_string(),
            ));
        }
        if self.by.trim().is_empty() {
            return Err(TaskError::Invalid(
                "task comment actor must not be empty".to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ArtifactManifestV2 {
    pub schema_version: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ArtifactManifestFileV2>,
}

impl ArtifactManifestV2 {
    pub fn validate(&self) -> Result<(), TaskError> {
        validate_schema_version(self.schema_version, "artifact manifest")?;
        for file in &self.files {
            file.validate()?;
        }
        Ok(())
    }
}

/// The trusted class of an artifact's writer, stamped by Orbit from the write
/// path that stored it. Unlike `created_by`, which records a caller-chosen
/// label, no tool input or environment label can select it.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactWriter {
    /// Orbit's own deterministic machinery, such as owner evidence
    /// fulfilment or the review gate.
    System,
    /// A human operator surface (the bare CLI or the dashboard) with no
    /// agent identity and outside any managed run.
    Operator,
}

/// Provenance for an artifact payload whose stored blob was confirmed
/// unrecoverable and explicitly marked lost by an operator-scoped repair.
///
/// Keeping the manifest entry intact with its original `path`, `blob`,
/// `sha256`, `size_bytes`, and metadata preserves task history and provenance
/// while distinguishing operator-acknowledged loss from silent corruption.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ArtifactPayloadLoss {
    /// RFC 3339 timestamp when the operator acknowledged the missing payload.
    pub acknowledged_at: DateTime<Utc>,
    /// Operator actor label recorded when acknowledging the loss.
    pub acknowledged_by: String,
    /// Non-empty explanation recorded by the operator.
    pub reason: String,
}

impl ArtifactPayloadLoss {
    pub fn validate(&self) -> Result<(), TaskError> {
        if self.acknowledged_by.trim().is_empty() {
            return Err(TaskError::Invalid(
                "artifact payload_loss acknowledged_by must not be empty".to_string(),
            ));
        }
        if self.reason.trim().is_empty() {
            return Err(TaskError::Invalid(
                "artifact payload_loss reason must not be empty".to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ArtifactManifestFileV2 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Box<crate::identity::RecordActor>>,
    /// Authenticated or trusted put-time origin, never an actor-label inference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<crate::task::ExecutionLocation>,
    /// Trusted writer class of the latest put. Absent for agent tool calls,
    /// claimed-worker evidence, and artifacts stored before writer classes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub writer: Option<ArtifactWriter>,
    pub path: String,
    pub blob: String,
    /// Lowercase hex SHA-256 digest; writers encode it with [`crate::identity::lower_hex`].
    pub sha256: String,
    pub media_type: String,
    pub size_bytes: u64,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    /// Operator-acknowledged unrecoverable loss of this entry's stored blob.
    /// Absent for live blobs; when present, original hash, size, and metadata
    /// stay intact and a verified byte-identical restore clears this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload_loss: Option<ArtifactPayloadLoss>,
}

impl ArtifactManifestFileV2 {
    pub fn validate(&self) -> Result<(), TaskError> {
        validate_relative_artifact_path(&self.path)?;
        validate_relative_artifact_path(&self.blob)?;
        if !crate::identity::is_lower_sha256_hex(&self.sha256) {
            return Err(TaskError::Invalid(
                "artifact sha256 must be 64 lowercase hexadecimal characters".to_string(),
            ));
        }
        if self.media_type.trim().is_empty() {
            return Err(TaskError::Invalid(
                "artifact media type must not be empty".to_string(),
            ));
        }
        if self.created_by.trim().is_empty() {
            return Err(TaskError::Invalid(
                "artifact created_by must not be empty".to_string(),
            ));
        }
        if let Some(loss) = &self.payload_loss {
            loss.validate()?;
        }
        Ok(())
    }
}

impl TaskArtifactMetadata for ArtifactManifestFileV2 {
    fn actor(&self) -> Option<&crate::identity::RecordActor> {
        self.actor.as_deref()
    }

    fn payload_loss(&self) -> Option<&ArtifactPayloadLoss> {
        self.payload_loss.as_ref()
    }

    fn path(&self) -> &str {
        &self.path
    }

    fn media_type(&self) -> &str {
        &self.media_type
    }

    fn size(&self) -> u64 {
        self.size_bytes
    }

    fn created_by(&self) -> Option<&str> {
        let trimmed = self.created_by.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        }
    }
}

/// Common metadata interface for task artifacts across manifest and runtime DTO representations.
pub trait TaskArtifactMetadata {
    fn path(&self) -> &str;
    fn media_type(&self) -> &str;
    fn size(&self) -> u64;
    fn created_by(&self) -> Option<&str>;

    fn actor(&self) -> Option<&crate::identity::RecordActor> {
        None
    }

    fn payload_loss(&self) -> Option<&ArtifactPayloadLoss> {
        None
    }
}

impl TaskArtifactMetadata for crate::task::TaskArtifact {
    fn path(&self) -> &str {
        &self.path
    }

    fn media_type(&self) -> &str {
        &self.media_type
    }

    fn size(&self) -> u64 {
        self.content.len() as u64
    }

    fn created_by(&self) -> Option<&str> {
        self.created_by
            .as_deref()
            .map(str::trim)
            .filter(|trimmed| !trimmed.is_empty())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelationCycleFamily {
    Blocking,
    Hierarchy,
}

pub fn is_valid_orb_task_id(id: &str) -> bool {
    let Some((prefix, suffix)) = id.split_once('-') else {
        return false;
    };
    is_valid_task_id_prefix(prefix)
        && !suffix.is_empty()
        && suffix.chars().all(|character| character.is_ascii_digit())
}

/// Validate a stored task-id prefix. `ORB` remains valid for migrated machines;
/// other artifact namespaces cannot be interpreted as tasks.
pub fn is_valid_task_id_prefix(prefix: &str) -> bool {
    (2..=5).contains(&prefix.len())
        && prefix.bytes().all(|byte| byte.is_ascii_uppercase())
        && !matches!(prefix, "ADR" | "L" | "F")
}

pub fn task_id_prefix(id: &str) -> Option<&str> {
    is_valid_orb_task_id(id).then(|| id.split_once('-').map(|(prefix, _)| prefix))?
}

pub fn parse_task_number(id: &str) -> Option<u32> {
    is_valid_orb_task_id(id)
        .then(|| id.split_once('-').map(|(_, suffix)| suffix))?
        .and_then(|suffix| suffix.parse().ok())
}

pub fn validate_orb_task_id(id: &str) -> Result<(), TaskError> {
    if is_valid_orb_task_id(id) {
        return Ok(());
    }
    Err(TaskError::Invalid(format!(
        "task id '{id}' must match <2-5 uppercase-letter prefix>-<digits>"
    )))
}

pub fn format_task_id(prefix: &str, value: u32) -> Result<String, TaskError> {
    if !is_valid_task_id_prefix(prefix) {
        return Err(TaskError::Invalid(format!(
            "task id prefix '{prefix}' must be 2-5 uppercase ASCII letters and must not use a reserved artifact namespace"
        )));
    }
    // Minted ids are zero-padded to at least five digits. Parsers accept wider ids.
    Ok(format!("{prefix}-{value:05}"))
}

pub fn validate_task_relations_for_source(
    source_id: &str,
    relations: &[TaskRelation],
    existing_edges: &[TaskRelationEdge],
) -> Result<(), TaskError> {
    // Existing edges are assumed acyclic; this check only rejects new edges that close a cycle.
    validate_orb_task_id(source_id)?;
    let mut seen = BTreeSet::new();
    validate_relation_edges(existing_edges)?;
    for relation in relations {
        validate_target_for(relation.relation_type, &relation.target)?;
        if relation.regression.is_some()
            && relation.relation_type != TaskRelationType::RegressionFrom
        {
            return Err(TaskError::Invalid(format!(
                "task relation {:?} -> '{}' must not carry a `regression` classification; only regression_from accepts one",
                relation.relation_type, relation.target
            )));
        }
        if let Some(regression) = &relation.regression {
            regression.validate_sites().map_err(TaskError::Invalid)?;
        }
        if relation.target == source_id {
            return Err(TaskError::Invalid(format!(
                "task relation from '{source_id}' must not target itself"
            )));
        }
        let key = (relation.relation_type, relation.target.as_str());
        if !seen.insert(key) {
            return Err(TaskError::Invalid(duplicate_relation_message(
                relation.relation_type,
                &relation.target,
            )));
        }
    }

    for relation in relations {
        if let Some(family) = cyclic_relation_family(relation.relation_type) {
            let mut graph = relation_graph_for_family(family, existing_edges);
            for candidate in relations {
                if cyclic_relation_family(candidate.relation_type) == Some(family) {
                    graph
                        .entry(source_id.to_string())
                        .or_default()
                        .insert(candidate.target.clone());
                }
            }
            if reaches(&graph, &relation.target, source_id) {
                return Err(TaskError::Invalid(format!(
                    "task relation {:?} from '{}' to '{}' would create a cycle",
                    relation.relation_type, source_id, relation.target
                )));
            }
        }
    }

    Ok(())
}

/// [`validate_task_relations_for_source`] for every source of one replacement
/// set, against `edges`: the whole graph once the set lands, so it holds each
/// source's own relations too.
///
/// The verdict is the same, but the cost grows with `edges` rather than with
/// sources times edges. Only a graph that holds a cycle is checked again source
/// by source, to tell a cycle a source closes from one that was already there.
pub fn validate_task_relations_for_sources(
    sources: &[(&str, &[TaskRelation])],
    edges: &[TaskRelationEdge],
) -> Result<(), TaskError> {
    validate_relation_edges(edges)?;
    for (source_id, relations) in sources {
        validate_task_relations_for_source(source_id, relations, &[])?;
    }
    if [
        RelationCycleFamily::Blocking,
        RelationCycleFamily::Hierarchy,
    ]
    .into_iter()
    .all(|family| family_is_acyclic(family, edges))
    {
        return Ok(());
    }
    for (source_id, relations) in sources {
        validate_task_relations_for_source(source_id, relations, edges)?;
    }
    Ok(())
}

fn validate_relation_edges(edges: &[TaskRelationEdge]) -> Result<(), TaskError> {
    for edge in edges {
        validate_orb_task_id(&edge.source)?;
        validate_orb_task_id(&edge.target)?;
        if edge.source == edge.target {
            return Err(TaskError::Invalid(format!(
                "task relation from '{}' must not target itself",
                edge.source
            )));
        }
    }
    Ok(())
}

/// Refusal text for a repeated `(relation_type, target)` edge. A `BlockedBy`
/// duplicate names the two creation inputs that produce that edge so callers
/// know to supply the prerequisite once; every other type keeps the generic
/// supply-once correction.
fn duplicate_relation_message(relation_type: TaskRelationType, target: &str) -> String {
    if relation_type == TaskRelationType::BlockedBy {
        format!(
            "duplicate task relation {relation_type:?} -> '{target}': 'dependencies' and a 'blocked_by' entry in 'relations' represent the same prerequisite edge; supply '{target}' once (remove it from one of the two fields)"
        )
    } else {
        format!(
            "duplicate task relation {relation_type:?} -> '{target}': supply each relation once"
        )
    }
}

fn validate_target_for(relation_type: TaskRelationType, target: &str) -> Result<(), TaskError> {
    match relation_type {
        TaskRelationType::CoveredBy => {
            if is_valid_orb_task_id(target) {
                return Ok(());
            }
            let reference = ExternalRef::parse_key(target)?;
            if reference.system == "github-pr"
                && (reference.id.parse::<u64>().is_ok_and(|number| number > 0)
                    || url::Url::parse(&reference.id).is_ok_and(|url| {
                        let parts = url.path().trim_matches('/').split('/').collect::<Vec<_>>();
                        url.scheme() == "https"
                            && url.host_str() == Some("github.com")
                            && url.username().is_empty()
                            && url.password().is_none()
                            && url.query().is_none()
                            && url.fragment().is_none()
                            && parts.len() == 4
                            && !parts[0].is_empty()
                            && !parts[1].is_empty()
                            && parts[2] == "pull"
                            && parts[3].parse::<u64>().is_ok_and(|n| n > 0)
                    }))
            {
                return Ok(());
            }
            Err(TaskError::Invalid(
                "covered_by target must be a task id or github-pr:<number or GitHub PR URL>".into(),
            ))
        }
        TaskRelationType::Produces | TaskRelationType::Resolves => {
            if is_valid_orb_task_id(target)
                || is_valid_friction_id(target)
                || is_valid_adr_id(target)
            {
                return Ok(());
            }
            Err(TaskError::Invalid(format!(
                "relation target '{target}' must be an ORB-/F-/ADR- id"
            )))
        }
        TaskRelationType::BlockedBy
        | TaskRelationType::ChildOf
        | TaskRelationType::SpawnedFrom
        | TaskRelationType::RegressionFrom
        | TaskRelationType::Supersedes
        | TaskRelationType::RelatedTo => validate_orb_task_id(target),
    }
}

/// Serialize task artifact metadata for task discovery and projection surfaces (`task.show`).
///
/// Emits bounded metadata only (`path`, `media_type`, `size`, `created_by`); payload content
/// is never included and must be retrieved explicitly via `orbit.task.artifact.get`.
pub fn serialize_task_artifacts<T: TaskArtifactMetadata>(artifacts: &[T]) -> serde_json::Value {
    serde_json::Value::Array(
        artifacts
            .iter()
            .map(|artifact| {
                let mut object = serde_json::Map::new();
                object.insert(
                    "path".to_string(),
                    serde_json::Value::String(artifact.path().to_string()),
                );
                object.insert(
                    "media_type".to_string(),
                    serde_json::Value::String(artifact.media_type().to_string()),
                );
                if let Some(created_by) = artifact.created_by() {
                    object.insert(
                        "created_by".to_string(),
                        serde_json::Value::String(created_by.to_string()),
                    );
                }
                if let Some(actor) = artifact.actor() {
                    object.insert("actor".into(), serde_json::json!(actor));
                }
                if let Some(payload_loss) = artifact.payload_loss() {
                    object.insert("payload_loss".into(), serde_json::json!(payload_loss));
                }
                object.insert(
                    "size".to_string(),
                    serde_json::Value::Number(serde_json::Number::from(artifact.size())),
                );
                serde_json::Value::Object(object)
            })
            .collect(),
    )
}

/// The canonical form of an artifact path: the key the artifact store records.
///
/// [`validate_relative_artifact_path`] accepts surrounding whitespace,
/// duplicate or trailing slashes and interior `.` components, because `Path`
/// components drop them, but refuses a leading `./`. This function also strips
/// leading `./` prefixes before validation; the store keys the artifact under
/// this canonical form. A guard that decides on an artifact's name must
/// decide on this form, and forward it, never the raw request string. The
/// form is a fixpoint: trimming or normalizing it again changes nothing, so
/// `./ review-gate.json` cannot surface a leading space a later trim drops.
pub fn canonical_artifact_path(raw: &str) -> Result<String, TaskError> {
    let mut trimmed = raw.trim();
    while let Some(rest) = trimmed.strip_prefix("./") {
        trimmed = rest.trim_start();
    }
    validate_relative_artifact_path(trimmed)?;
    let mut parts = Vec::new();
    for component in Path::new(trimmed).components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy()),
            _ => {
                return Err(TaskError::Invalid(format!(
                    "artifact path '{trimmed}' must be canonical"
                )));
            }
        }
    }
    Ok(parts.join("/"))
}

pub fn validate_relative_artifact_path(path: &str) -> Result<(), TaskError> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err(TaskError::Invalid(
            "artifact path must not be empty".to_string(),
        ));
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(TaskError::Invalid(format!(
            "artifact path '{trimmed}' must be relative"
        )));
    }
    if trimmed.contains('\\') {
        return Err(TaskError::Invalid(format!(
            "artifact path '{trimmed}' must use slash separators"
        )));
    }
    let mut has_normal_component = false;
    for component in path.components() {
        match component {
            Component::ParentDir => {
                return Err(TaskError::Invalid(format!(
                    "artifact path '{trimmed}' must not contain '..'"
                )));
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(TaskError::Invalid(format!(
                    "artifact path '{trimmed}' must be relative"
                )));
            }
            Component::CurDir => {
                // Manifest paths are stored canonical; writers may strip a leading "./" before validation.
                return Err(TaskError::Invalid(format!(
                    "artifact path '{trimmed}' must not contain '.' components"
                )));
            }
            Component::Normal(_) => {
                has_normal_component = true;
            }
        }
    }
    if !has_normal_component {
        return Err(TaskError::Invalid(
            "artifact path must contain at least one path component".to_string(),
        ));
    }
    Ok(())
}

fn validate_schema_version(schema_version: u32, label: &str) -> Result<(), TaskError> {
    if schema_version == TASK_ARTIFACT_SCHEMA_VERSION {
        return Ok(());
    }
    Err(TaskError::Invalid(format!(
        "{label} schema_version must be {TASK_ARTIFACT_SCHEMA_VERSION}, got {schema_version}"
    )))
}

fn cyclic_relation_family(relation_type: TaskRelationType) -> Option<RelationCycleFamily> {
    match relation_type {
        TaskRelationType::BlockedBy => Some(RelationCycleFamily::Blocking),
        TaskRelationType::ChildOf => Some(RelationCycleFamily::Hierarchy),
        // Temporal and associative relation types are queryable metadata, not reachability families.
        TaskRelationType::SpawnedFrom => None,
        TaskRelationType::RegressionFrom
        | TaskRelationType::Supersedes
        | TaskRelationType::RelatedTo
        | TaskRelationType::CoveredBy
        | TaskRelationType::Produces
        | TaskRelationType::Resolves => None,
    }
}

fn relation_graph_for_family(
    family: RelationCycleFamily,
    edges: &[TaskRelationEdge],
) -> BTreeMap<OrbitId, BTreeSet<OrbitId>> {
    let mut graph = BTreeMap::new();
    for edge in edges {
        if cyclic_relation_family(edge.relation_type) == Some(family) {
            graph
                .entry(edge.source.clone())
                .or_insert_with(BTreeSet::new)
                .insert(edge.target.clone());
        }
    }
    graph
}

/// Whether one family's edges hold no cycle: remove every task no remaining
/// edge points at until none is left, which a cycle's own tasks never allow.
fn family_is_acyclic(family: RelationCycleFamily, edges: &[TaskRelationEdge]) -> bool {
    let mut targets: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut incoming: BTreeMap<&str, usize> = BTreeMap::new();
    for edge in edges {
        if cyclic_relation_family(edge.relation_type) == Some(family) {
            targets.entry(&edge.source).or_default().push(&edge.target);
            incoming.entry(&edge.source).or_default();
            *incoming.entry(&edge.target).or_default() += 1;
        }
    }
    let mut ready = incoming
        .iter()
        .filter(|(_, count)| **count == 0)
        .map(|(id, _)| *id)
        .collect::<Vec<_>>();
    let mut removed = 0;
    while let Some(id) = ready.pop() {
        removed += 1;
        for target in targets.get(id).into_iter().flatten() {
            if let Some(count) = incoming.get_mut(target) {
                *count -= 1;
                if *count == 0 {
                    ready.push(target);
                }
            }
        }
    }
    removed == incoming.len()
}

fn reaches(graph: &BTreeMap<OrbitId, BTreeSet<OrbitId>>, start: &str, target: &str) -> bool {
    let mut stack = vec![start.to_string()];
    let mut seen = BTreeSet::new();
    while let Some(current) = stack.pop() {
        if current == target {
            return true;
        }
        if !seen.insert(current.clone()) {
            continue;
        }
        if let Some(next) = graph.get(&current) {
            stack.extend(next.iter().cloned());
        }
    }
    false
}

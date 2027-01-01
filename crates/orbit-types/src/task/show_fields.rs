//! Canonical `orbit.task.show` field-projection vocabulary.
//!
//! CLI help, MCP/tool schema text, validation errors, and JSON projectors
//! must all draw from this list. Most stable keys in the public task DTO and
//! enrichments added by the unprojected readout are projectable; exceptions
//! returned only when `fields` is omitted include
//! `resolvable_pilot_admission_hold`, `crew_source`, and `url` (when a public
//! URL is configured), which are not projection selectors.
//! Sidecars (`comments`, `history`, `artifacts`), fields whose canonical form
//! depends on other tasks (`resolved_dependencies`, `relations`), and the
//! host-local crew enrichments (`resolved_crew`, `crew_model`,
//! `crew_unresolved`, `os_requirement`, `placement_wait`) still need a
//! runtime fetch; the
//! `pilot_warnings` and `pilot_notes` enrichments read the latest pilot audit sidecar; the
//! remaining fields are projected from the record itself.

use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

use crate::task::{
    ArtifactManifestFileV2, GITHUB_PR_EXTERNAL_REF_SYSTEM, LazyTaskReferenceIndex, Task,
    TaskOsRequirement, TaskPilotState, TaskStatus, project_task_relations_lazily,
    resolve_task_dependencies_lazily, task_readiness_json,
};

/// Defines the authoritative `orbit.task.show` `--fields` / `fields` / `field`
/// vocabulary and its comma-separated form from one name list, so the two can
/// no longer drift.
macro_rules! define_task_show_projection_fields {
    ($first:literal $(, $rest:literal)* $(,)?) => {
        /// Authoritative `orbit.task.show` `--fields` / `fields` / `field` vocabulary.
        pub const TASK_SHOW_PROJECTION_FIELDS: &[&str] = &[$first $(, $rest)*];
        /// Comma-separated form of [`TASK_SHOW_PROJECTION_FIELDS`].
        pub const TASK_SHOW_PROJECTION_FIELDS_CSV: &str =
            concat!($first $(, ", ", $rest)*);
    };
}

define_task_show_projection_fields!(
    "id",
    "workspace",
    "parent_id",
    "title",
    "description",
    "acceptance_criteria",
    "dependencies",
    "resolved_dependencies",
    "tags",
    "hold",
    "required_tools",
    "granted_tools",
    "requires_labels",
    "not_before",
    "started_at",
    "scheduled_hold",
    "plan",
    "execution_summary",
    "context_files",
    "created_by",
    "created_by_model",
    "actor",
    "planned_by",
    "implemented_by",
    "status",
    "terminal",
    "priority",
    "complexity",
    "type",
    "pr_status",
    "external_refs",
    "relations",
    "source_task_id",
    "job_run_id",
    "job_run_machine",
    "crew",
    "resolved_crew",
    "crew_model",
    "crew_unresolved",
    "os_requirement",
    "placement_wait",
    "experiments",
    "readiness",
    "pilot_warnings",
    "pilot_notes",
    "open_decisions",
    "final_recovery",
    "completion_hold",
    "orchestrator",
    "orchestrator_model",
    "orchestrator_model_source",
    "origin",
    "rule_fingerprint",
    "created_at",
    "updated_at",
    "comments",
    "history",
    "artifacts",
);

/// Stable top-level keys of the base task JSON, in output order.
///
/// [`task_base_json`] emits exactly these keys, plus the conditional
/// `granted_tools`, `requires_labels`, `not_before`, `os_requirement` and `readiness` keys. Sidecars are deliberately
/// absent because each surface attaches them after the base is built, but
/// remain projectable through the vocabulary above.
pub const TASK_SHOW_PUBLIC_DTO_FIELDS: &[&str] = &[
    "id",
    "parent_id",
    "title",
    "description",
    "acceptance_criteria",
    "dependencies",
    "resolved_dependencies",
    "tags",
    "required_tools",
    "plan",
    "execution_summary",
    "context_files",
    "created_by",
    "created_by_model",
    "planned_by",
    "implemented_by",
    "status",
    "priority",
    "complexity",
    "type",
    "pr_status",
    "external_refs",
    "relations",
    "source_task_id",
    "job_run_id",
    "job_run_machine",
    "crew",
    "crew_source",
    "orchestrator",
    "orchestrator_model",
    "orchestrator_model_source",
    "origin",
    "created_at",
    "updated_at",
];

/// The `orbit.task.show` selector that answers with the task's delivery
/// observation instead of a record projection. It is not a task field: it
/// reads the run that delivered the task and combines with no other field.
pub const TASK_SHOW_DELIVERY_FIELD: &str = "delivery";

/// Whether `name` is in the canonical show-projection vocabulary.
pub fn is_task_show_projection_field(name: &str) -> bool {
    TASK_SHOW_PROJECTION_FIELDS.contains(&name)
}

/// Actionable error for a name that is not in the vocabulary.
pub fn unknown_task_show_field_message(name: &str) -> String {
    let message =
        format!("unknown field selector `{name}`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}");
    match name {
        "final_validation_commands" => format!(
            "{message}. Read `final_validation_commands` only from the injected execution envelope as `task.final_validation_commands`; it is absent when empty and is not an `orbit.task.show` field."
        ),
        "blocked_by" => format!(
            "{message}. Use `dependencies`, `resolved_dependencies` or `relations` instead."
        ),
        "warnings" => format!(
            "{message}. `warnings` is optional write-response metadata, not a task field, and is absent when empty. To receive it, omit `fields` on the original valid `orbit.task.add` or `orbit.task.update` request: an unprojected object response carries any warnings. Do not replay a write that succeeded or whose outcome is unknown; check with `orbit.task.show` first."
        ),
        "fleet_notices" => format!(
            "{message}. Read open notices from injected prompt data `task.fleet_notices` or `orbit.notice.list`; `fleet_notices` is not an `orbit.task.show` field."
        ),
        "steering" => format!(
            "{message}. Read the injected steering snapshot as `task.steering`; `steering` is not an `orbit.task.show` field."
        ),
        "workspace_path" => format!(
            "{message}. Pass the workspace filter in the `workspace` argument to `orbit.task.show`; `workspace_path` is not a projection field."
        ),
        "pilot" => format!(
            "{message}. Read the `pilot` object from a task-pilot receipt comment and its assessment from that comment's artifact path; `pilot` is not an `orbit.task.show` field."
        ),
        "pilot_assessment" => format!(
            "{message}. `pilot_assessment` is not a projection field; read `pilot_warnings`, `pilot_notes` or `readiness` for the pilot's findings, or the `pilot` object and `assessment_artifact` on a task-pilot receipt comment."
        ),
        "snapshot" => format!(
            "{message}. `snapshot` is a boolean request parameter, not a task-record projection field; pass `snapshot: true` with `workspace` to `orbit.task.show` for the bounded versioned snapshot."
        ),
        "workspace_id" => format!(
            "{message}. `workspace_id` is not a projection field; select the `workspace` projection for `{{id, name}}` or pass the `workspace` filter argument."
        ),
        "review" => format!(
            "{message}. `review` is not a task projection field; read review material from the task context, description, comments or artifacts."
        ),
        "task" => format!(
            "{message}. The injected task is task context, not a projection field; call `orbit.task.show` with `id` and omit `fields` for the full task readout."
        ),
        "finding_fingerprint" => format!(
            "{message}. Read `finding_fingerprint` from the injected task context for an invalid-review-finding task; it is not a projection field."
        ),
        "blocked_reason" => format!(
            "{message}. `blocked_reason` is not a task projection field; select `history` to read the status-transition note that records why the task was blocked."
        ),
        "block" => format!(
            "{message}. `block` is not a task projection field; select `hold` for an active hold or `history` to read the status-transition note that records why the task was blocked."
        ),
        "related_to" => format!(
            "{message}. `related_to` is a relation type; select `relations` to read task relations."
        ),
        "completed_at" => format!(
            "{message}. There is no completion timestamp in the projection; use `status` for the lifecycle state or `updated_at` for the latest change. `created_at` is the task creation time."
        ),
        "created" => format!(
            "{message}. Use `created_at` for the creation time, `updated_at` for the latest change, or `status` for the current lifecycle state."
        ),
        "pr_url" | "pr_number" | "pr" => format!(
            "{message}. `{name}` is not a projection field; use `pr_status` for the pull-request status and `external_refs` for the pull-request number and recorded URL (the latest `github-pr` ref is first; its `id` is the number and its `url` is present only when recorded)."
        ),
        "url" => format!(
            "{message}. `url` is not a projection field; it is returned on an unprojected single-task result only when a public URL is configured. Omit `fields` to receive it."
        ),
        "crew_source" => format!(
            "{message}. `crew_source` is not a projection field; it is returned when `fields` is omitted and records the task's crew assignment provenance. For projected crew data, select `crew`, `resolved_crew` or `crew_model`."
        ),
        "resolvable_pilot_admission_hold" => format!(
            "{message}. `resolvable_pilot_admission_hold` is not a projection field; it is returned when `fields` is omitted. It is derived independently of `pilot_warnings`."
        ),
        _ => message,
    }
}

/// Whether the task status refuses the writes an implementer must make.
///
/// This is the canonical predicate for both the injected task envelope and
/// the derived `orbit.task.show` `terminal` projection. `Done` rejects every
/// non-comment mutation, while `Archived` admits only a restore to backlog;
/// neither permits an implementation execution summary.
pub fn refuses_implementer_writes(status: TaskStatus) -> bool {
    matches!(status, TaskStatus::Done | TaskStatus::Archived)
}

/// The `os_requirement` enrichment: the host operating systems the task's
/// `os:` tags admit, parsed. Host-backed read surfaces replace this with the
/// effective intersection with the stored crew executor and its source.
/// `None` for a task without an `os:` tag. A host omits the key only when
/// neither tags nor the stored crew constrain its OS.
pub fn task_os_requirement_json(task: &Task) -> Option<Value> {
    let requirement = TaskOsRequirement::from_tags(&task.tags);
    (!requirement.is_unrestricted()).then(|| {
        json!({
            "any_of": requirement.any_of,
            "invalid": requirement.invalid,
            "describe": requirement.describe_hosts(),
            "source": {"tags": requirement.any_of.iter().map(|os| os.tag()).collect::<Vec<_>>()},
        })
    })
}

/// `external_refs` in the order `orbit task show` presents them: the latest
/// recorded `github-pr` first, so the task's current delivery is the one the
/// record reports. Storage appends (`push_external_ref_if_missing`), so the
/// last recorded pull request is the current one; a requeued task that opened
/// a fresh pull request would otherwise keep reporting the closed earlier one
/// first. Non-PR refs follow the pull requests in their recorded order.
///
/// Every surface that serves a task record reads this order through
/// [`task_show_record_field_json`], so list rows, projections and compact write
/// responses agree with show.
pub fn ordered_external_refs_for_show(
    refs: &[crate::task::ExternalRef],
) -> Vec<crate::task::ExternalRef> {
    let mut prs: Vec<crate::task::ExternalRef> = refs
        .iter()
        .filter(|reference| reference.system == GITHUB_PR_EXTERNAL_REF_SYSTEM)
        .cloned()
        .collect();
    prs.reverse();
    let others: Vec<crate::task::ExternalRef> = refs
        .iter()
        .filter(|reference| reference.system != GITHUB_PR_EXTERNAL_REF_SYSTEM)
        .cloned()
        .collect();
    prs.into_iter().chain(others).collect()
}

/// JSON for a Task-local (non-sidecar) projection field.
///
/// `os_requirement` here is a tags-only fallback; hosts replace it with their
/// crew-aware readout. Returns `None` for sidecar names, cross-task fields
/// (`resolved_dependencies`, `relations`), the crew enrichments a host resolves
/// (`resolved_crew`, `crew_model`, `crew_unresolved`), workspace-dependent
/// readiness, and unknown names.
pub fn task_show_record_field_json(task: &Task, field: &str) -> Option<Value> {
    match field {
        "id" => Some(json!(task.id)),
        "parent_id" => Some(json!(task.parent_id())),
        "title" => Some(json!(task.title)),
        "description" => Some(json!(task.description)),
        "acceptance_criteria" => Some(json!(task.acceptance_criteria)),
        "dependencies" => Some(json!(task.dependencies())),
        "tags" => Some(json!(task.tags)),
        "hold" => Some(json!(task.hold)),
        "required_tools" => Some(json!(task.required_tools)),
        "granted_tools" => Some(json!(task.granted_tools)),
        "requires_labels" => Some(json!(task.requires_labels)),
        "not_before" => Some(json!(task.not_before.map(crate::task::format_not_before))),
        "plan" => Some(json!(task.plan)),
        "execution_summary" => Some(json!(task.execution_summary)),
        "context_files" => Some(json!(task.context_files)),
        "created_by" => Some(json!(task.created_by)),
        "created_by_model" => Some(json!(task.created_by_model)),
        "planned_by" => Some(json!(task.planned_by)),
        "implemented_by" => Some(json!(task.implemented_by)),
        "type" => Some(json!(task.task_type.to_string())),
        "status" => Some(json!(task.status.to_string())),
        "terminal" => Some(json!(refuses_implementer_writes(task.status))),
        "priority" => Some(json!(task.priority.to_string())),
        "complexity" => Some(json!(task.complexity.map(|value| value.to_string()))),
        "pr_status" => Some(json!(task.pr_status)),
        "external_refs" => Some(json!(ordered_external_refs_for_show(&task.external_refs))),
        "source_task_id" => Some(json!(task.source_task_id())),
        "job_run_id" => Some(json!(task.job_run_id)),
        "job_run_machine" => Some(json!(task.job_run_machine)),
        "crew" => Some(json!(task.crew)),
        "os_requirement" => Some(task_os_requirement_json(task).unwrap_or(Value::Null)),
        "orchestrator" => Some(json!(task.orchestrator)),
        "orchestrator_model" => Some(json!(task.orchestrator_model)),
        "orchestrator_model_source" => Some(json!(
            task.orchestrator_model_source.map(|source| source.as_str())
        )),
        "origin" => Some(json!(task.origin.map(|value| value.as_str()))),
        "rule_fingerprint" => Some(json!(task.rule_fingerprint)),
        "created_at" => Some(json!(task.created_at.to_rfc3339())),
        "updated_at" => Some(json!(task.updated_at.to_rfc3339())),
        _ => None,
    }
}

/// JSON for a projection field whose canonical form depends on other tasks:
/// `resolved_dependencies` and `relations`, resolved against `status_by_id`.
/// `None` for every other name.
pub fn task_show_reference_field_json(
    task: &Task,
    field: &str,
    status_by_id: &BTreeMap<String, TaskStatus>,
) -> Option<Value> {
    reference_field_json(task, field, &LazyTaskReferenceIndex::new(status_by_id))
}

fn reference_field_json(
    task: &Task,
    field: &str,
    reference_index: &LazyTaskReferenceIndex<'_>,
) -> Option<Value> {
    match field {
        "resolved_dependencies" => Some(json!(
            resolve_task_dependencies_lazily(task, reference_index)
                .into_iter()
                .map(|dependency| dependency.label())
                .collect::<Vec<_>>()
        )),
        "relations" => Some(json!(project_task_relations_lazily(task, reference_index))),
        _ => None,
    }
}

/// The base task JSON every read surface shares: CLI `--json`, the tool host
/// (`orbit.task.show`, `orbit.task.list`, write responses) and the dashboard.
///
/// It carries [`TASK_SHOW_PUBLIC_DTO_FIELDS`] in that order, each with the
/// value its `--fields` projection answers, plus optional fields such as
/// `hold`, `granted_tools`, `not_before`, `os_requirement` and `readiness`.
/// A surface adds its own sidecars and extras to the returned object. A host
/// specializes `os_requirement` with the stored crew executor constraint.
pub fn task_base_json(
    task: &Task,
    status_by_id: &BTreeMap<String, TaskStatus>,
    pilot: TaskPilotState,
) -> Map<String, Value> {
    let mut object = Map::new();
    // Both reference fields share one prefix index, built only if a target
    // needs it: building it scans the whole status snapshot.
    let reference_index = LazyTaskReferenceIndex::new(status_by_id);
    for &field in TASK_SHOW_PUBLIC_DTO_FIELDS {
        let value = match field {
            // Stored crew provenance; part of the record but not yet a
            // `--fields` selector.
            "crew_source" => json!(task.crew_source),
            _ => task_show_record_field_json(task, field)
                .or_else(|| reference_field_json(task, field, &reference_index))
                .unwrap_or(Value::Null),
        };
        object.insert(field.to_string(), value);
    }
    if !task.granted_tools.is_empty() {
        object.insert("granted_tools".to_string(), json!(task.granted_tools));
    }
    if let Some(hold) = &task.hold {
        object.insert("hold".to_string(), json!(hold));
    }
    if !task.requires_labels.is_empty() {
        object.insert("requires_labels".to_string(), json!(task.requires_labels));
    }
    if let Some(rule_fingerprint) = &task.rule_fingerprint {
        object.insert("rule_fingerprint".to_string(), json!(rule_fingerprint));
    }
    if let Some(not_before) = task.not_before {
        object.insert(
            "not_before".to_string(),
            json!(crate::task::format_not_before(not_before)),
        );
    }
    if let Some(requirement) = task_os_requirement_json(task) {
        object.insert("os_requirement".to_string(), requirement);
    }
    if let Some(readiness) = task_readiness_json(task, pilot) {
        object.insert("readiness".to_string(), readiness);
    }
    object
}

/// The full-record `artifacts` manifest: every stored artifact's path, media
/// type, size, digest and provenance, without content.
///
/// This is the shape `orbit task show --json`, `orbit.task.show` and the
/// dashboard detail carry; the bounded `artifacts` field projection uses
/// [`crate::task::serialize_task_artifacts`] instead.
pub fn task_artifact_manifest_json(files: &[ArtifactManifestFileV2]) -> Value {
    Value::Array(
        files
            .iter()
            .map(|file| {
                let mut value = json!({
                    "path": file.path,
                    "media_type": file.media_type,
                    "size_bytes": file.size_bytes,
                    "sha256": file.sha256,
                    "created_by": file.created_by,
                    "created_at": file.created_at.to_rfc3339(),
                });
                if let Some(actor) = &file.actor {
                    value["actor"] = json!(actor);
                }
                if let Some(payload_loss) = &file.payload_loss {
                    value["payload_loss"] = json!(payload_loss);
                }
                value
            })
            .collect(),
    )
}

//! Friction authorization, workspace selectors and report projection.

use orbit_common::OrbitError;
use orbit_common::governance::friction::effective_title;
use orbit_common::governance::operation::OperationInput;
use orbit_store::contract::{IdentifiedFriction, StoredFrictionRecord};
use orbit_types::record::FrictionRecord;
use orbit_types::tool::{McpCapability, McpTransport, ToolSessionContext};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use crate::runtime::Base;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::workspace::catalog::{FederatedWorkspaceTarget, WorkspaceScope};

#[derive(Clone, Default)]
pub(crate) struct ReadOptions {
    pub(crate) scope: Option<String>,
    pub(crate) origin: Option<String>,
    pub(crate) applies_to: Option<String>,
}

impl ReadOptions {
    pub(crate) fn parse(input: &OperationInput) -> Result<Self, OrbitError> {
        Ok(Self {
            scope: input.optional_string("scope")?,
            origin: input.optional_string("origin")?,
            applies_to: input.optional_string("applies_to")?,
        })
    }

    pub(crate) fn uses_hub_query(&self) -> bool {
        self.scope.is_some() || self.origin.is_some() || self.applies_to.is_some()
    }

    pub(crate) fn resolve(
        &self,
        runtime: &Stored,
        hub_granted: bool,
    ) -> Result<ReadScope, OrbitError> {
        let shared = match self.scope.as_deref() {
            None | Some("workspace") => false,
            Some("shared") => true,
            Some(_) => {
                return Err(OrbitError::InvalidInput(
                    "scope must be workspace or shared".into(),
                ));
            }
        };
        let own = runtime.base().workspace_id()?;
        let current = runtime
            .base()
            .workspace_runtime_binding()
            .and_then(|binding| {
                runtime
                    .workspace_catalog()?
                    .resolve_scope(&WorkspaceScope::Selectors(vec![
                        binding.logical_workspace_id.clone(),
                    ]))
                    .ok()?
                    .into_iter()
                    .next()
            });
        let mut origins = BTreeMap::from([(own.clone(), current)]);
        let mut roots = BTreeMap::from([(
            own.clone(),
            crate::runtime::stored::friction::files_root(runtime.base()),
        )]);
        if shared
            && hub_granted
            && let Some(catalog) = runtime.workspace_catalog()
        {
            for target in catalog.resolve_scope(&WorkspaceScope::AllRegistered)? {
                if is_current(runtime.base(), &own, &target.workspace_id) {
                    origins.insert(own.clone(), Some(target));
                    continue;
                }
                if self
                    .origin
                    .as_deref()
                    .is_some_and(|selector| !target_matches_origin(&target, selector))
                {
                    continue;
                }
                let owner = catalog.open_observational(&target)?;
                if !owner.base().role().is_replica() && !owner.base().role().is_worker() {
                    let id = owner.base().workspace_id()?;
                    roots.entry(id.clone()).or_insert_with(|| {
                        crate::runtime::stored::friction::files_root(owner.base())
                    });
                    origins.entry(id).or_insert(Some(target));
                }
            }
        }
        if let Some(selector) = &self.origin {
            // Resolve only against the authorized set; an inaccessible origin
            // behaves the same as an unknown one.
            origins.retain(|id, target| {
                id == selector
                    || (id == &own
                        && (is_current(runtime.base(), &own, selector)
                            || runtime.base().workspace_label() == *selector))
                    || target
                        .as_ref()
                        .is_some_and(|target| target_matches_origin(target, selector))
            });
        }
        let applies_to = self
            .applies_to
            .as_deref()
            .and_then(|selector| workspace_tag_id(runtime, selector, true).ok());
        if self.applies_to.is_some() && applies_to.is_none() {
            origins.clear();
        }
        // An observational open never imports a partition's legacy corpus, so
        // bring each admitted partition up to date before the shared query.
        let mut pending = Vec::new();
        for (id, target) in &origins {
            let ready = match roots.get(id) {
                Some(root) => {
                    crate::runtime::stored::friction::prepare_partition(runtime, id, root)?
                }
                None => false,
            };
            if !ready {
                pending.push(target.as_ref().map_or_else(
                    || runtime.base().workspace_label(),
                    |target| target.name.clone(),
                ));
            }
        }
        Ok(ReadScope {
            origins,
            applies_to,
            pending,
        })
    }
}

pub(crate) struct ReadScope {
    pub(crate) origins: BTreeMap<String, Option<FederatedWorkspaceTarget>>,
    pub(crate) applies_to: Option<String>,
    /// Names of admitted workspaces whose legacy reports are not yet imported,
    /// so the rows read for them are incomplete.
    pub(crate) pending: Vec<String>,
}

impl ReadScope {
    pub(crate) fn partitions(&self) -> Vec<String> {
        self.origins.keys().cloned().collect()
    }

    /// A note naming each admitted workspace the read could not fully cover.
    pub(crate) fn coverage_note(&self) -> Option<String> {
        (!self.pending.is_empty()).then(|| {
            format!(
                "incomplete friction coverage: legacy reports in {} are not imported yet; \
                 a writable friction read in that workspace imports them",
                self.pending.join(", ")
            )
        })
    }
}

fn is_current(runtime: &Base, own: &str, selector: &str) -> bool {
    selector == own
        || runtime
            .workspace_runtime_binding()
            .is_some_and(|binding| binding.logical_workspace_id == selector)
}

fn target_matches_origin(target: &FederatedWorkspaceTarget, selector: &str) -> bool {
    target.workspace_id == selector || target.name == selector
}

/// Resolve an applicability tag to a logical registry ID. Persisting a tag
/// says where a report applies, and carries no grants over that workspace.
pub(crate) fn workspace_tag_id(
    runtime: &Stored,
    selector: &str,
    allow_retired_id: bool,
) -> Result<String, OrbitError> {
    let own = runtime.base().workspace_id()?;
    if let Some(binding) = runtime.base().workspace_runtime_binding()
        && (is_current(runtime.base(), &own, selector)
            || runtime.base().workspace_label() == selector)
    {
        return Ok(binding.logical_workspace_id.clone());
    }
    if let Some(catalog) = runtime.workspace_catalog()
        && let Ok(targets) =
            catalog.resolve_scope(&WorkspaceScope::Selectors(vec![selector.to_string()]))
        && let Some(target) = targets.first()
    {
        return Ok(target.workspace_id.clone());
    }
    // A previously issued logical ID is still useful after removal.
    if allow_retired_id && orbit_types::identity::validate_workspace_id(selector).is_ok() {
        return Ok(selector.to_string());
    }
    Err(OrbitError::InvalidInput(format!(
        "unknown applicability workspace '{selector}'"
    )))
}

pub(crate) fn tool_hub_granted(runtime: &Run, session: &ToolSessionContext) -> bool {
    let operator = match session.transport {
        Some(McpTransport::Local) | None if session.effective_capabilities.is_empty() => {
            crate::runtime::authorization::resolved_caller_capabilities(
                runtime.base().env(),
                session,
            )
            .contains(&McpCapability::Operator)
        }
        _ => session
            .effective_capabilities
            .contains(&McpCapability::Operator),
    };
    operator && session.worker_invocation.is_none() && can_widen(runtime.stored())
}

pub(crate) fn can_widen(runtime: &crate::runtime::Stored) -> bool {
    !runtime.base().role().is_replica()
        && !runtime.base().role().is_worker()
        && !runtime.task().held_by_owner()
        && !crate::runtime::run_input::managed_run_context_from_env(runtime.base().env())
}

/// Current registry names for display. An unregistered ID stays visible
/// as the stored ID, so the record remains editable after a removal.
pub(crate) fn workspace_names(runtime: &crate::runtime::Stored) -> BTreeMap<String, String> {
    runtime
        .workspace_catalog()
        .and_then(|catalog| catalog.resolve_scope(&WorkspaceScope::AllRegistered).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|target| (target.workspace_id, target.name))
        .collect()
}

fn workspace_tag(id: &str, names: &BTreeMap<String, String>) -> String {
    format!("workspace:{}", names.get(id).map_or(id, String::as_str))
}

pub(crate) fn render_applicability(
    value: &mut Value,
    targets: &[String],
    names: &BTreeMap<String, String>,
) {
    if targets.is_empty() {
        return;
    }
    value["applicable_workspace_ids"] = json!(targets);
    if let Some(tags) = value["tags"].as_array_mut() {
        tags.extend(targets.iter().map(|id| json!(workspace_tag(id, names))));
        tags.sort_unstable_by(|left, right| left.as_str().cmp(&right.as_str()));
        tags.dedup();
    }
}

/// Add `canonical_id` and the origin `workspace_id` to one record's JSON.
/// The legacy `id` field keeps the monthly ID scoped clients address.
pub(crate) fn identify(mut value: Value, workspace_id: &str, canonical_id: Option<&str>) -> Value {
    if let Some(object) = value.as_object_mut() {
        object.insert("canonical_id".to_string(), json!(canonical_id));
        object.insert("workspace_id".to_string(), json!(workspace_id));
    }
    value
}

pub(crate) fn record_to_json(stored: StoredFrictionRecord) -> Result<Value, OrbitError> {
    let mut value = serde_json::to_value(&stored.record)
        .map_err(|error| OrbitError::Store(format!("serialize friction record: {error}")))?;
    if let Some(object) = value.as_object_mut() {
        // ADR-0345: `path` stays on the wire, but it now reports the legacy
        // evidence file an imported record came from and `null` for anything
        // written after the SQLite cutover — never a fabricated location.
        object.insert(
            "path".to_string(),
            match &stored.path {
                Some(path) => json!(path.to_string_lossy()),
                None => Value::Null,
            },
        );
        // `title` is always present on the wire: a record written before the
        // field existed derives one here rather than reaching consumers blank.
        object.insert("title".to_string(), json!(record_title(&stored.record)));
    }
    Ok(value)
}

fn record_title(record: &FrictionRecord) -> String {
    effective_title(record.title.as_deref(), &record.body, &record.id)
}

pub(crate) fn shared_record_json(
    row: IdentifiedFriction,
    origins: &BTreeMap<String, Option<FederatedWorkspaceTarget>>,
    names: &BTreeMap<String, String>,
) -> Result<Value, OrbitError> {
    let targets = row.stored.applicable_workspace_ids.clone();
    let mut value = identify(
        record_to_json(row.stored)?,
        &row.workspace_id,
        row.canonical_id.as_deref(),
    );
    let name = origins
        .get(&row.workspace_id)
        .and_then(Option::as_ref)
        .map(|target| target.name.as_str())
        .unwrap_or(&row.workspace_id);
    value["origin_workspace_name"] = json!(name);
    render_applicability(&mut value, &targets, names);
    Ok(value)
}

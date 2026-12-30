//! Auto-task CRUD [ORB-10149]: the shared domain surface behind both the CLI
//! (`orbit auto-task …`) and the MCP tools (`orbit.auto_task.*`). Definitions
//! are YAML under `<local_orbit_dir>/auto_tasks/<name>.yaml`;
//! linked-worktree reads fall back per name to the shared workspace catalog.
//! These methods are the single choke point that reads/writes them, so both
//! entry points stay consistent. A managed worker's `orbit.auto_task.*` writes
//! are routed to the owner host before reaching this surface, so its
//! `local_orbit_dir` is the registered checkout the host clock reads.
//! Direct CLI writes from a linked worktree still use that worktree's root.
//! Disabling is a [`super::toggle`]; removal is the separate audited delete in
//! [`super::delete`].
//!
//! Reads return the effective definition: the YAML body with its operator
//! settings applied ([`super::settings`]). On a shipped default whose body is
//! still managed, `update` and `toggle` write only the settings table when
//! the change is limited to settings fields; a body edit forks the file.
//!
//! `mint` (CLI-only by design — see `docs/design/mcp-bridge/2_design.md`)
//! rides here too: it mints a task from a definition on demand by reusing the
//! scheduler's mint path, so there is exactly one template→task mapping.
//! `show` and `mint` resolve a definition only through the confined lookup:
//! a single in-scope name, a real `auto_tasks` directory, and a regular
//! definition file, checked before any definition bytes are read.

use orbit_automation::auto_tasks::settings::load_settings_table;
use orbit_common::OrbitError;
use orbit_common::fs::io::{atomic_write_text, with_exclusive_file_lock};
use orbit_types::task::{
    GRANTED_TOOLS_FIELD, Task, TaskComplexity, TaskPriority, TaskStatus, TaskType,
    normalize_required_tools,
};
use orbit_types::workflow::{
    AUTO_TASK_SCHEMA_VERSION, AutoTaskDefinition, AutoTaskSchedule, AutoTaskTemplate, DedupePolicy,
    is_valid_auto_task_name,
};
use std::path::{Path, PathBuf};

use super::loader::{AutoTaskCollection, auto_tasks_dir, collect_auto_tasks, definition_path};
use super::schedule::validate_schedule;
use super::schedule_edit::{admit_schedule, stage_schedule};
use super::scheduler::mint_task;
use super::setting::AutoTaskForkNotice;
use super::state::cursor_state_path;
use crate::app::automation::condition::record_condition_disabled;
use crate::app::automation::consumer_key;
use crate::app::task;
use crate::migrate::tool_name::heal_local_auto_task_tool_names_best_effort;
use crate::runtime::Base;
use crate::runtime::Run;

/// Parameters for creating a definition.
#[derive(Debug, Clone)]
pub struct AutoTaskAddParams {
    pub name: String,
    pub description: String,
    pub schedule: AutoTaskSchedule,
    pub template: AutoTaskTemplate,
    pub dedupe: DedupePolicy,
}

/// Present-field patch for updating a definition. Absent fields are unchanged.
/// A checked `enabled` change goes through
/// [`auto_task_toggle_command`](super::toggle::auto_task_toggle_command) instead.
#[derive(Debug, Clone, Default)]
pub struct AutoTaskUpdateParams {
    pub waive_batch: Option<orbit_types::workflow::automation::WaiveBatchRequest>,
    pub description: Option<String>,
    pub schedule: Option<AutoTaskSchedule>,
    pub dedupe: Option<DedupePolicy>,
    pub template: Option<AutoTaskTemplatePatch>,
    pub enabled: Option<bool>,
    /// Replacement operator grant for minted tasks; an empty list clears it.
    /// The tool chokepoint admits a caller that supplies it only under
    /// operator authority.
    pub granted_tools: Option<Vec<String>>,
    /// Append the bundled contract the effective body omits, preserving
    /// every other field. Cannot be combined with another edit.
    pub adopt_bundled_contract: bool,
}

/// Present-field template patch, merged with the latest definition under the
/// cursor lock. Absent fields are unchanged; present collections replace them.
#[derive(Debug, Clone, Default)]
pub struct AutoTaskTemplatePatch {
    pub title: Option<String>,
    pub description: Option<String>,
    pub acceptance_criteria: Option<Vec<String>>,
    pub task_type: Option<TaskType>,
    pub tags: Option<Vec<String>>,
    pub required_tools: Option<Vec<String>>,
    pub context_files: Option<Vec<String>>,
    pub priority: Option<TaskPriority>,
    /// `Some(None)` clears the assessment; `None` leaves it unchanged.
    pub complexity: Option<Option<TaskComplexity>>,
    /// `Some(None)` clears the override; `None` leaves it unchanged.
    pub crew: Option<Option<String>>,
    pub status: Option<TaskStatus>,
}

impl AutoTaskTemplatePatch {
    fn apply(self, template: &mut AutoTaskTemplate) {
        if let Some(title) = self.title {
            template.title = title;
        }
        if let Some(description) = self.description {
            template.description = description;
        }
        if let Some(acceptance_criteria) = self.acceptance_criteria {
            template.acceptance_criteria = acceptance_criteria;
        }
        if let Some(task_type) = self.task_type {
            template.task_type = task_type;
        }
        if let Some(tags) = self.tags {
            template.tags = tags;
        }
        if let Some(required_tools) = self.required_tools {
            template.required_tools = normalize_required_tools(required_tools);
        }
        if let Some(context_files) = self.context_files {
            template.context_files = context_files;
        }
        if let Some(priority) = self.priority {
            template.priority = priority;
        }
        if let Some(complexity) = self.complexity {
            template.complexity = complexity;
        }
        if let Some(crew) = self.crew {
            template.crew = crew;
        }
        if let Some(status) = self.status {
            template.status = status;
        }
    }
}

/// A full template names every field, retaining whole-template replacement
/// semantics for registry-tool callers, including clearing optional fields.
impl From<AutoTaskTemplate> for AutoTaskTemplatePatch {
    fn from(template: AutoTaskTemplate) -> Self {
        Self {
            title: Some(template.title),
            description: Some(template.description),
            acceptance_criteria: Some(template.acceptance_criteria),
            task_type: Some(template.task_type),
            tags: Some(template.tags),
            required_tools: Some(template.required_tools),
            context_files: Some(template.context_files),
            priority: Some(template.priority),
            complexity: Some(template.complexity),
            crew: Some(template.crew),
            status: Some(template.status),
        }
    }
}

/// Create a new auto-task definition. Fails if a definition with the same
/// name already exists (update or toggle it instead). The cursor sidecar
/// lock serializes the existence check, stale settings removal and write
/// with the other definition writers. Settings failures publish no file.
pub fn auto_task_add(
    rt: &Run,
    params: AutoTaskAddParams,
) -> Result<AutoTaskDefinition, OrbitError> {
    auto_task_add_with_operator_grant(rt, params, Vec::new())
}

/// [`auto_task_add`] for a definition whose minted tasks carry
/// `granted_tools`. The tool chokepoint admits a caller that supplies a
/// grant only under operator authority; nothing else may call this with
/// one.
pub fn auto_task_add_with_operator_grant(
    rt: &Run,
    params: AutoTaskAddParams,
    granted_tools: Vec<String>,
) -> Result<AutoTaskDefinition, OrbitError> {
    write_new_auto_task(rt, params, granted_tools, None)
}

pub(crate) fn write_new_auto_task(
    rt: &Run,
    mut params: AutoTaskAddParams,
    granted_tools: Vec<String>,
    enabled: Option<bool>,
) -> Result<AutoTaskDefinition, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let state_path = cursor_state_path(&rt.base().paths().state_dir);
    with_exclusive_file_lock(&state_path, "auto-task cursor", || {
        admit_schedule(&params.schedule)?;
        params.template.required_tools = normalize_required_tools(params.template.required_tools);
        let now = chrono::Utc::now().to_rfc3339();
        let actor = write_actor(rt.base());
        let definition = AutoTaskDefinition {
            schema_version: AUTO_TASK_SCHEMA_VERSION,
            name: params.name,
            description: params.description,
            // Delivery definitions start disabled until reviewed; a
            // condition starts disabled so enabling it runs the enable
            // dry run.
            enabled: enabled.unwrap_or(!matches!(
                params.schedule,
                AutoTaskSchedule::Deliveries { .. } | AutoTaskSchedule::Condition { .. }
            )),
            schedule: params.schedule,
            template: params.template,
            dedupe: params.dedupe,
            // A mint-time precondition is configured in the definition YAML
            // the workspace owns, not through the create surfaces.
            skip_if_unchanged: None,
            skip_unless_blocked_candidates: false,
            // Like the preconditions above: declared in the workspace's YAML.
            completion: None,
            granted_tools: normalize_required_tools(granted_tools),
            created_by: Some(actor.clone()),
            created_at: now.clone(),
            updated_by: Some(actor),
            updated_at: now,
        };
        validate_auto_task(rt, &definition)?;
        task::refuse_run_bound_tool_names(
            rt.host(),
            GRANTED_TOOLS_FIELD,
            &definition.granted_tools,
        )?;
        task::validate_granted_tools(rt, &definition.granted_tools)?;

        let collection = validated_auto_tasks(rt.base(), &definition.name)?;
        let path = definition_path(&rt.base().paths().local_dir, &definition.name);
        if path.exists()
            || collection
                .definitions
                .iter()
                .any(|loaded| loaded.definition.name == definition.name)
        {
            return Err(OrbitError::InvalidInput(format!(
                "auto-task '{}' already exists; update or toggle it instead",
                definition.name
            )));
        }
        refuse_condition_enable_storm(rt, None, &definition)?;
        super::setting::drop_auto_task_settings(rt.base(), &definition.name)?;
        write_auto_task(rt.base(), &definition)?;
        Ok(definition)
    })
}

/// List every definition in this workspace (stable filename order).
///
/// Fail-closed load errors are surfaced as an error only when nothing
/// loaded — a single malformed file must not hide the definitions that do
/// work. Anything skipped is still reported: it is logged here and stands
/// as a `faulty` row on the `orbit doctor` artifacts surface, so a
/// definition that silently stopped firing is discoverable [ORB-10800].
pub fn auto_task_list(rt: &Base) -> Result<Vec<AutoTaskDefinition>, OrbitError> {
    let collection = super::read::collect_readable_auto_tasks(rt);
    require_loaded(&collection)?;
    Ok(collection
        .definitions
        .into_iter()
        .map(|loaded| loaded.definition)
        .collect())
}

/// Show one effective definition by name, preferring the checkout-local
/// file and falling back to the shared workspace catalog. Settings come
/// from the same catalog as the body. `None` means neither has the name.
///
/// Absolute paths, parent-directory traversal, and any other name that is
/// not a single definition stem are rejected before the filesystem is
/// consulted. A symlinked `auto_tasks` directory or a non-regular
/// definition entry is refused before its bytes are read.
pub fn auto_task_show(rt: &Base, name: &str) -> Result<Option<AutoTaskDefinition>, OrbitError> {
    let Some((root, path)) = super::read::auto_task_read_source(rt, name)? else {
        return Ok(None);
    };
    auto_task_show_path(rt, &root, &path, name).map(Some)
}

pub(super) fn auto_task_show_at(
    rt: &Base,
    root: &Path,
    name: &str,
) -> Result<Option<AutoTaskDefinition>, OrbitError> {
    let Some(path) = confined_definition_path(root, name)? else {
        return Ok(None);
    };
    auto_task_show_path(rt, root, &path, name).map(Some)
}

fn auto_task_show_path(
    _rt: &Base,
    root: &Path,
    path: &Path,
    name: &str,
) -> Result<AutoTaskDefinition, OrbitError> {
    let raw = std::fs::read_to_string(path)
        .map_err(|error| OrbitError::Io(format!("read {}: {error}", path.display())))?;
    let mut definition = orbit_common::protocol::yaml::parse_auto_task_yaml(&raw)?;
    // A definition written before tool families reads with family
    // actions; mint, sync and the upgrade pass rewrite the file
    // [ORB-23552].
    if let Some(required_tools) =
        orbit_types::tool::family_action_tool_names(&definition.template.required_tools)
    {
        definition.template.required_tools = required_tools;
    }
    if definition.name != name {
        return Err(OrbitError::InvalidInput(format!(
            "auto-task file stem '{name}' does not match definition name '{}'",
            definition.name
        )));
    }
    let settings = load_settings_table(&auto_tasks_dir(root))
        .map_err(|error| OrbitError::InvalidInput(format!("auto-task '{name}': {error}")))?;
    if let Some(entry) = settings.get(&definition.name) {
        entry.apply(&mut definition);
        definition.validate()?;
    }
    // The same load-time checks discovery runs, so a definition the
    // scheduler and `auto_task_list` refuse is refused here too.
    validate_schedule(&definition.schedule)?;
    orbit_automation::auto_tasks::loader::check_auto_task_conditions(&definition)
        .map_err(OrbitError::InvalidInput)?;
    Ok(definition)
}

/// Apply a present-field patch to a definition.
pub fn auto_task_update(
    rt: &Run,
    name: &str,
    params: AutoTaskUpdateParams,
) -> Result<AutoTaskDefinition, OrbitError> {
    auto_task_update_with_fork(rt, name, params, |_, _| Ok(())).map(|(definition, _)| definition)
}

/// Apply a present-field patch to a definition, returning a fork notice when
/// the edit moves a managed shipped default into a local fork.
///
/// `admit` judges a field edit against the definition it replaces, under the
/// same lock as the write. A waiver and a contract adoption do not reach it.
pub(super) fn auto_task_update_with_fork(
    rt: &Run,
    name: &str,
    params: AutoTaskUpdateParams,
    admit: impl FnOnce(&AutoTaskDefinition, &AutoTaskDefinition) -> Result<(), OrbitError>,
) -> Result<(AutoTaskDefinition, Option<AutoTaskForkNotice>), OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    if let Some(request) = &params.waive_batch {
        let definition = require_validated_auto_task(rt.base(), name)?;
        if params.description.is_some()
            || params.schedule.is_some()
            || params.dedupe.is_some()
            || params.template.is_some()
            || params.enabled.is_some()
            || params.granted_tools.is_some()
            || params.adopt_bundled_contract
        {
            return Err(OrbitError::InvalidInput(
                "waive_batch cannot be combined with a definition edit".into(),
            ));
        }
        let consumer = consumer_key(rt.stored(), "auto-task", name)?;
        let actor = write_actor(rt.base());
        orbit_automation::delivery::waive(
            &rt.stored().sqlite_store()?,
            &consumer,
            request,
            &actor,
            chrono::Utc::now(),
        )
        .map_err(orbit_automation::automation_error_to_orbit)?;
        return Ok((definition, None));
    }

    if params.adopt_bundled_contract {
        if params.description.is_some()
            || params.schedule.is_some()
            || params.dedupe.is_some()
            || params.template.is_some()
            || params.enabled.is_some()
            || params.granted_tools.is_some()
            || params.waive_batch.is_some()
        {
            return Err(OrbitError::InvalidInput(
                "adopt_bundled_contract cannot be combined with a definition edit".into(),
            ));
        }
        let bundled =
            super::setting::bundled_run_failure_definition(rt.base().workspace_base_branch())
                .ok_or_else(|| {
                    OrbitError::InvalidInput(format!(
                        "auto-task '{name}' has no bundled contract to adopt"
                    ))
                })?;
        let current = require_validated_auto_task(rt.base(), name)?;
        if current.name != super::setting::RUN_FAILURE_PATTERNS_NAME {
            return Err(OrbitError::InvalidInput(format!(
                "auto-task '{name}' has no bundled contract to adopt"
            )));
        }
        // A body that already carries the contract is returned as loaded:
        // adopting it must not write an edit stamp or a settings entry.
        let mut probe = current.clone();
        if !super::setting::adopt_bundled_run_failure_contract(&mut probe, &bundled) {
            return Ok((current, None));
        }
        return try_edit_auto_task_with_fork(rt, name, |definition| {
            if definition.name != super::setting::RUN_FAILURE_PATTERNS_NAME {
                return Err(OrbitError::InvalidInput(format!(
                    "auto-task '{name}' has no bundled contract to adopt"
                )));
            }
            super::setting::adopt_bundled_run_failure_contract(definition, &bundled);
            Ok(())
        });
    }

    if let Some(schedule) = &params.schedule {
        admit_schedule(schedule)?;
    }
    // Checked when the grant changes, never on an unrelated edit: a tool
    // that later became unavailable must not block the kill-switch. Mint
    // checks the stored grant again.
    if let Some(granted_tools) = &params.granted_tools {
        task::refuse_run_bound_tool_names(rt.host(), GRANTED_TOOLS_FIELD, granted_tools)?;
        task::validate_granted_tools(rt, granted_tools)?;
    }

    try_edit_auto_task_with_fork(rt, name, |definition| {
        let before = definition.clone();
        if let Some(description) = params.description {
            definition.description = description;
        }
        if let Some(schedule) = params.schedule {
            stage_schedule(definition, None, schedule)?;
        }
        if let Some(dedupe) = params.dedupe {
            definition.dedupe = dedupe;
        }
        if let Some(template) = params.template {
            template.apply(&mut definition.template);
        }
        if let Some(enabled) = params.enabled {
            definition.enabled = enabled;
        }
        if let Some(granted_tools) = params.granted_tools {
            definition.granted_tools = normalize_required_tools(granted_tools);
        }
        admit(&before, definition)
    })
}

/// Required-tool warnings for a definition that an update just returned.
///
/// A waiver is persisted before this check runs, so on the waive path a
/// tool problem is reported as a warning: the waiver stands and the command
/// must not fail on it.
pub fn auto_task_update_tool_warnings(
    rt: &Run,
    definition: &AutoTaskDefinition,
    waived: bool,
) -> Result<Vec<String>, OrbitError> {
    let mut warnings = match task::validate_required_tools(rt, &definition.template.required_tools)
    {
        Ok(warnings) => warnings,
        Err(error) if waived => vec![error.to_string()],
        Err(error) => return Err(error),
    };
    if let Some(stale) = super::setting::stale_auto_task_contract(rt.base(), definition) {
        warnings.push(format!(
            "stale contract: '{}' omits {} (missing: {}); {}",
            definition.name,
            stale.contract,
            stale.missing.join(", "),
            stale.remediation
        ));
    }
    Ok(warnings)
}

/// Mint one task from a definition on demand — the manual counterpart to a
/// scheduler fire, so a new or edited definition can be exercised without
/// waiting for its cron slot [ORB-10439].
///
/// The mint is **unconditional**: schedule due-math, `dedupe`, and
/// `enabled` are all ignored, and the host-local cursor at
/// `<orbit_dir>/state/auto-tasks.json` is neither read nor written — an
/// operator naming a definition explicitly means it, and a manual mint must
/// not perturb scheduler state. Lookup and task creation do share that
/// cursor's lock with deletion and scheduler admission. The definition is
/// loaded again under the lock, so a delete that wins admission removes
/// the file before a task exists, and a mint that wins admission is an
/// open task by the time a non-force delete checks. Admission does not load
/// or save the cursor, so its bytes stay identical. Because it reuses the
/// scheduler's `mint_task`, the result is field-for-field identical to a fired
/// instance, provenance tag and `system_created` marker included; that also
/// means an open manually minted instance is visible to `skip_if_open` dedupe on
/// the next pass, exactly as a fired one would be.
///
/// An unknown name is an `InvalidInput` error naming the definition.
/// Escaped lookups fail the same way, before a task is created: mint loads
/// the definition only through the confined checkout-local lookup. Shared
/// definitions exposed by read fallback do not become mint authority.
pub fn auto_task_mint(rt: &Run, name: &str) -> Result<Task, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    // A definition that still names pre-family tools is rewritten before
    // it mints [ORB-23552].
    heal_local_auto_task_tool_names_best_effort(rt.base());
    // Fail closed before admission. This copy is not mint authority: a
    // concurrent delete can remove the file before the lock is held.
    let preloaded = require_local_auto_task(rt.base(), name)?;
    task::validate_required_tools(rt, &preloaded.template.required_tools)?;
    // Same cursor sidecar lock as the scheduler and `auto_task_delete`.
    // Do not load or save the cursor: bytes stay unchanged, and a
    // malformed cursor must not block an explicit mint.
    let state_path = cursor_state_path(&rt.base().paths().state_dir);
    with_exclusive_file_lock(&state_path, "auto-task cursor", || {
        let definition = require_local_auto_task(rt.base(), name)?;
        task::validate_required_tools(rt, &definition.template.required_tools)?;
        let task = mint_task(rt, &definition)?;
        Ok(task)
    })
}

/// Resolve `<orbit_dir>/auto_tasks/<name>.yaml` without following a lookup
/// outside that directory.
///
/// Name checks run first, so a traversal or absolute lookup never becomes
/// a path. The directory and file checks use `symlink_metadata`, which
/// does not follow the final component, and only a regular file is
/// returned for reading.
pub(super) fn confined_definition_path(
    root: &Path,
    name: &str,
) -> Result<Option<PathBuf>, OrbitError> {
    if !in_scope_lookup_name(name) {
        return Err(OrbitError::InvalidInput(format!(
            "auto-task lookup '{name}' is not an in-scope definition name"
        )));
    }

    let definitions = auto_tasks_dir(root);
    match std::fs::symlink_metadata(&definitions) {
        Ok(metadata) => {
            let file_type = metadata.file_type();
            if file_type.is_symlink() || !file_type.is_dir() {
                return Err(OrbitError::InvalidInput(
                    "auto_tasks must be a regular directory directly under the workspace Orbit directory"
                        .into(),
                ));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(OrbitError::Io(format!(
                "inspect auto_tasks directory {}: {error}",
                definitions.display()
            )));
        }
    }

    let path = definition_path(root, name);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) => {
            let file_type = metadata.file_type();
            if file_type.is_symlink() || !file_type.is_file() {
                return Err(OrbitError::InvalidInput(format!(
                    "auto-task '{name}' must be a regular definition file directly under auto_tasks"
                )));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(OrbitError::Io(format!(
                "inspect auto-task '{name}' at {}: {error}",
                path.display()
            )));
        }
    }
    Ok(Some(path))
}

pub(crate) fn require_local_auto_task(
    rt: &Base,
    name: &str,
) -> Result<AutoTaskDefinition, OrbitError> {
    auto_task_show_at(rt, &rt.paths().local_dir, name)?
        .ok_or_else(|| super::read::auto_task_missing(rt, name, false))
}

pub(super) fn require_validated_auto_task(
    rt: &Base,
    name: &str,
) -> Result<AutoTaskDefinition, OrbitError> {
    find_validated_auto_task(rt, name)?
        .ok_or_else(|| super::read::auto_task_missing(rt, name, false))
}

/// The validated definition of `name`, or `None` when no definition of
/// that name exists. A definition stored at a non-canonical path is an
/// error, as in [`require_validated_auto_task`].
pub(super) fn find_validated_auto_task(
    rt: &Base,
    name: &str,
) -> Result<Option<AutoTaskDefinition>, OrbitError> {
    let Some(loaded) = validated_auto_tasks(rt, name)?
        .definitions
        .into_iter()
        .find(|loaded| loaded.definition.name == name)
    else {
        return Ok(None);
    };
    if !is_canonical_definition_path(rt, &loaded.path, name) {
        return Err(OrbitError::InvalidInput(format!(
            "auto-task '{name}' must be stored at its canonical .yaml path before editing"
        )));
    }
    Ok(Some(loaded.definition))
}

/// Whether `loaded` is exactly `<local_dir>/auto_tasks/<name>.yaml`.
///
/// Discovery resolves symlinks in the Orbit directory before listing, so a
/// loaded path is symlink-free while `local_dir` may reach the same
/// directory through a symlinked ancestor (macOS `/tmp` and `/var`, or a
/// symlinked home). The definition's directory is resolved the same way and
/// its file name is appended unresolved, so a differently named file, or a
/// definition file that is itself a link, still does not match.
fn is_canonical_definition_path(rt: &Base, loaded: &Path, name: &str) -> bool {
    let expected = definition_path(&rt.paths().local_dir, name);
    let (Some(parent), Some(file_name)) = (expected.parent(), expected.file_name()) else {
        return false;
    };
    let resolved_parent = std::fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
    loaded == resolved_parent.join(file_name)
}

pub(super) fn validated_auto_tasks(
    rt: &Base,
    name: &str,
) -> Result<AutoTaskCollection, OrbitError> {
    let collection = collect_auto_tasks(&rt.paths().local_dir);
    if !collection.errors.is_empty() {
        return Err(OrbitError::InvalidInput(format!(
            "auto-task '{name}' definition load failed: {}",
            collection
                .errors
                .iter()
                .map(|error| error.path.as_ref().map_or_else(
                    || error.message.clone(),
                    |path| format!("{}: {}", path.display(), error.message),
                ))
                .collect::<Vec<_>>()
                .join("; ")
        )));
    }
    // Discovery already refuses two files sharing one name, as load errors.
    Ok(collection)
}

/// Read, patch, and write one definition under the cursor sidecar lock.
///
/// Scheduler admission revalidates its loaded revision under this lock, so
/// once an edit or toggle returns, no pass can admit the revision it
/// replaced. Reading inside the lock also serializes concurrent edits: each
/// patches the latest committed definition, so neither drops the other's
/// change. Like manual mint, this never loads or saves the cursor, so a
/// malformed cursor cannot block the kill-switch.
pub(super) fn try_edit_auto_task(
    rt: &Run,
    name: &str,
    edit: impl FnOnce(&mut AutoTaskDefinition) -> Result<(), OrbitError>,
) -> Result<AutoTaskDefinition, OrbitError> {
    try_edit_auto_task_with_fork(rt, name, edit).map(|(definition, _)| definition)
}

pub(super) fn try_edit_auto_task_with_fork(
    rt: &Run,
    name: &str,
    edit: impl FnOnce(&mut AutoTaskDefinition) -> Result<(), OrbitError>,
) -> Result<(AutoTaskDefinition, Option<AutoTaskForkNotice>), OrbitError> {
    let state_path = cursor_state_path(&rt.base().paths().state_dir);
    with_exclusive_file_lock(&state_path, "auto-task cursor", || {
        let mut definition = require_validated_auto_task(rt.base(), name)?;
        let before = definition.clone();
        edit(&mut definition)?;
        definition.updated_by = Some(write_actor(rt.base()));
        definition.updated_at = chrono::Utc::now().to_rfc3339();
        validate_auto_task(rt, &definition)?;
        refuse_condition_enable_storm(rt, Some(&before), &definition)?;
        let forked = super::setting::persist_auto_task_edit(rt.base(), &definition)?;
        if before.enabled
            && !definition.enabled
            && matches!(definition.schedule, AutoTaskSchedule::Condition { .. })
        {
            record_condition_disabled(
                rt.stored(),
                orbit_automation::condition::ConditionCarrier::AutoTask,
                name,
            );
        }
        // Settings re-apply over the body on load; return what loads.
        let reloaded = require_validated_auto_task(rt.base(), name)?;
        Ok((reloaded, forked))
    })
}

/// Enabling a condition, changing an enabled condition's epoch, or
/// enabling under `fire_existing` runs the enable dry run first, and more
/// current matches than `max_matches` refuses the write (§8, §9).
fn refuse_condition_enable_storm(
    rt: &Run,
    before: Option<&AutoTaskDefinition>,
    after: &AutoTaskDefinition,
) -> Result<(), OrbitError> {
    use crate::app::automation::condition::{ConditionDefinition, enable_preview};
    let Some(condition) = ConditionDefinition::of_auto_task(after) else {
        return Ok(());
    };
    if !after.enabled {
        return Ok(());
    }
    if let Some(before) = before
        && before.enabled
        && let Some(previous) = ConditionDefinition::of_auto_task(before)
        && previous.epoch()? == condition.epoch()?
    {
        return Ok(());
    }
    let preview = enable_preview(rt, &condition, chrono::Utc::now())?;
    match preview.refusal {
        Some(refusal) => Err(OrbitError::InvalidInput(format!(
            "auto-task '{}': {refusal} (sample: {})",
            after.name,
            preview.matches.join(", ")
        ))),
        None => Ok(()),
    }
}

fn validate_auto_task(rt: &Run, definition: &AutoTaskDefinition) -> Result<(), OrbitError> {
    definition.validate()?;
    task::validate_required_tools(rt, &definition.template.required_tools)?;
    // Load-time cron validation happens in the scheduler, but validating
    // here too means CRUD never persists a schedule the scheduler would
    // reject at fire time.
    validate_schedule(&definition.schedule)?;
    orbit_automation::auto_tasks::loader::check_auto_task_conditions(definition)
        .map_err(OrbitError::InvalidInput)?;
    // A definition still naming the retired `system` crew stays editable;
    // its mints route through the complexity pools [ORB-15663].
    if let Some(crew) = rt
        .host()
        .crew_unless_retired(definition.template.crew.as_deref())
    {
        rt.host().validate_crew_name(Some(crew))?;
    }
    Ok(())
}

pub(super) fn write_auto_task(
    rt: &Base,
    definition: &AutoTaskDefinition,
) -> Result<(), OrbitError> {
    // The runtime has already selected the definition root. A managed
    // tool call reaches this method only in the registered owner host.
    let path = definition_path(&rt.paths().local_dir, &definition.name);
    let yaml = serde_yaml::to_string(definition).map_err(|error| {
        OrbitError::Io(format!("encode auto-task '{}': {error}", definition.name))
    })?;
    atomic_write_text(&path, &yaml).map_err(|error| {
        OrbitError::Io(format!(
            "atomically refresh auto-task '{}' at {}: {error}",
            definition.name,
            path.display()
        ))
    })
}

fn write_actor(runtime: &Base) -> String {
    task::record_actor::write_provenance(runtime.actor_label())
        .actor
        .map_or_else(|| runtime.actor_label().to_owned(), |actor| actor.label)
}

/// A lookup may name only one definition stem. Absolute paths, `..`, and
/// extra components are rejected before they can be joined onto `auto_tasks`.
fn in_scope_lookup_name(name: &str) -> bool {
    is_valid_auto_task_name(name) && orbit_common::fs::path::is_single_path_component(name)
}

/// The fail-closed rule for one discovery pass: an error only when nothing
/// loaded, each skipped file logged either way.
pub(crate) fn require_loaded(collection: &AutoTaskCollection) -> Result<(), OrbitError> {
    for error in &collection.errors {
        tracing::warn!(
            target: "orbit.core.auto_tasks",
            path = %error.path.as_ref().map_or_else(
                || "<auto_tasks dir>".to_string(),
                |path| path.display().to_string()
            ),
            reason = error.message.as_str(),
            "auto-task definition failed to load and is treated as absent"
        );
    }
    if collection.definitions.is_empty() && !collection.errors.is_empty() {
        let detail = collection
            .errors
            .iter()
            .map(|error| {
                error.path.as_ref().map_or_else(
                    || error.message.clone(),
                    |path| format!("{}: {}", path.display(), error.message),
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        return Err(OrbitError::InvalidInput(format!(
            "no auto-task definition could be loaded; every definition failed fail-closed: {detail}"
        )));
    }
    Ok(())
}

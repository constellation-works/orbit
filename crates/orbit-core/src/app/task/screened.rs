//! Task add, update and approval as an operator or agent surface performs
//! them: the context-selector screening and every advisory warning run here,
//! once, so the CLI, the `orbit.task.*` tools and the dashboard only parse
//! their input and render the result.
//!
//! Internal callers keep the permissive writes ([`super::add::add_task`],
//! `crate::app::task::update_task`): task-pilot apply, automation
//! seeding and runtime host updates legitimately record targets a task is
//! about to create, and they have no one to warn.

use orbit_common::OrbitError;
use orbit_common::fs::selector::canonical_selector_in_workspace;
use orbit_types::task::{
    RegressionClassification, SeveritySource, Task, TaskArtifact, TaskHoldInput, TaskRelation,
    TaskRelationType, TaskStatus, backlog_footprint_warning, canonical_artifact_path,
    normalize_task_tags,
};
use orbit_types::tool::ToolSessionContext;
use orbit_types::workflow::automation::{BatchAttempt, COVERAGE_ARTIFACT, CoverageEvidence};
use orbit_types::workflow::{RESIDENT_MANDATE_ARTIFACT, RESIDENT_TAG};

use crate::app::port::TaskAutomation;
use crate::app::port::TaskResident;
use crate::app::task;
use crate::app::task::pilot::approval_blocker_warnings;
use crate::app::task::update::task_hold_notice;
use crate::app::task::{
    AppliedTaskUpdate, ContextCreationAuthorization, ResidentMandateAttachment, TaskAddParams,
    TaskAutomationPort, TaskResidentPort, TaskRow, TaskUpdateParams, compute_task_add_warnings,
    human_task_format_warnings,
};
use crate::runtime::Base;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::resolve_existing_root_traversal;
use crate::runtime::resolve_global_root;
use crate::runtime::run_input::managed_run_context_run_id_from_env;

/// How a surface's task write screens its `context_files`, and the managed
/// run its caller is bound to.
///
/// The binding comes only from a surface's trusted run envelope, never from
/// request input, so the constructors below are the only way to set it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskWriteScreen {
    allow_missing_context: bool,
    owner_run_id: Option<String>,
}

impl TaskWriteScreen {
    /// A caller no managed run vouches for, such as a dashboard request: the
    /// HTTP client is not the server process, so the server's own
    /// environment says nothing about who is calling.
    pub fn unbound(allow_missing_context: bool) -> Self {
        Self {
            allow_missing_context,
            owner_run_id: None,
        }
    }

    /// A caller running in this process, bound to the managed run Orbit
    /// stamped into its environment when it spawned it (the same envelope
    /// `orbit tool run` trusts). Outside a managed run it is unbound.
    pub fn from_process(env: &orbit_common::Env, allow_missing_context: bool) -> Self {
        Self::bound(
            allow_missing_context,
            managed_run_context_run_id_from_env(env),
        )
    }

    /// A caller bound to `owner_run_id` by the tool host's dispatch.
    pub(crate) fn bound(allow_missing_context: bool, owner_run_id: Option<String>) -> Self {
        Self {
            allow_missing_context,
            owner_run_id,
        }
    }

    pub(crate) fn owner_run_id(&self) -> Option<&str> {
        self.owner_run_id.as_deref()
    }
}

/// A screened task write: the stored task and what the write established
/// for its surface to render.
#[derive(Debug, Clone)]
pub struct ScreenedTaskWrite {
    pub task: Task,
    /// Post-write bundle when the write already holds one. Absent when a
    /// later read is required (evidence resume, a status change, or a write
    /// that does not publish a document or history row).
    pub(crate) row: Option<TaskRow>,
    /// Advisory signals about the stored task. None of them refused the write.
    pub warnings: Vec<String>,
    /// Canonical selectors stored without a verified anchor because the
    /// task's owning run declared them from its worktree. Empty for every
    /// strict write and for an explicit `allow_missing_context`.
    pub context_files_unverified: Vec<String>,
    /// Cycle-routine status for a written mandate, if any.
    pub(crate) resident_mandate_attachment: Option<ResidentMandateAttachment>,
}

impl From<Task> for ScreenedTaskWrite {
    /// A write with nothing to screen or warn about, such as a comment.
    fn from(task: Task) -> Self {
        Self {
            task,
            row: None,
            warnings: Vec::new(),
            context_files_unverified: Vec::new(),
            resident_mandate_attachment: None,
        }
    }
}

/// Which lifecycle rule a surface's status change is held to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TaskUpdateAuthority {
    /// The lifecycle table decides.
    #[default]
    Lifecycle,
    /// A human overrides the table (`orbit task update --force`, the
    /// dashboard's `force`); the tool surface never offers it.
    Forced,
}

/// Who makes an update: the agent and model it names, when known, and
/// whether its surface proved the caller to be the operator.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TaskUpdateIdentity {
    /// The writing agent.
    pub agent: Option<String>,
    /// The writing model.
    pub model: Option<String>,
    /// The surface resolved its caller to an unconfined operator. An update
    /// that names nobody is not an operator's for that reason alone.
    pub operator: bool,
}

impl TaskUpdateIdentity {
    /// The identity of a write this process makes for its own caller.
    pub(crate) fn of_process(rt: &Run, agent: Option<String>, model: Option<String>) -> Self {
        Self {
            agent,
            model,
            operator: rt.base().is_operator_write(&ToolSessionContext::default()),
        }
    }

    /// Whether the write is an operator's: a proven one that names no agent
    /// and no model.
    pub(crate) fn is_operator(&self) -> bool {
        self.operator && self.agent.is_none() && self.model.is_none()
    }
}

/// Create a task for an operator or agent surface.
///
/// Missing files with an existing parent receive a durable creation grant;
/// the explicit screen option also accepts other missing selectors. A
/// managed run may not create a `backlog` task in its own registry.
pub fn add_task_screened(
    rt: &Run,
    params: TaskAddParams,
    screen: &TaskWriteScreen,
    agent: Option<String>,
    model: Option<String>,
) -> Result<ScreenedTaskWrite, OrbitError> {
    add_task_screened_guarded(rt, params, screen, agent, model, None, None)
}

pub(crate) fn add_task_screened_guarded(
    rt: &Run,
    mut params: TaskAddParams,
    screen: &TaskWriteScreen,
    agent: Option<String>,
    model: Option<String>,
    action_key: Option<&str>,
    digest: Option<&str>,
) -> Result<ScreenedTaskWrite, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    refuse_live_backlog_create(rt.base(), params.status, screen)?;
    admit_regression_sites(rt.base(), Some(&mut params.relations), None)?;
    params.context_creation = if screen.allow_missing_context {
        task::authorize_missing_context(rt.base(), &params.context_files)?
    } else {
        task::authorize_files_with_existing_parents(rt.base(), &params.context_files)?
    };
    let creation_warnings = automatic_creation_warnings(&params.context_creation, screen);
    let parent_warning = params.parent_id.as_deref().and_then(|parent_id| {
        task::get_task(rt.stored(), parent_id)
            .err()
            .map(|error| match error {
                OrbitError::NotFound {
                    kind: orbit_common::NotFoundKind::Task,
                    ref id,
                    ..
                } if id == parent_id => {
                    format!("parent task '{parent_id}' was not found; creating subtask anyway")
                }
                error => format!(
                    "parent task '{parent_id}' could not be read: {error}; creating subtask anyway"
                ),
            })
    });
    let dependency_warnings = unreadable_dependency_warnings(rt.stored(), &params.dependencies);
    let requested_context_files = params.context_files.clone();

    let (task, mut warnings) = super::add::add_task_with_options(
        rt,
        params,
        super::add::TaskAddOptions {
            agent,
            model,
            action_key,
            request_digest: digest,
        },
    )?;
    warnings.extend(creation_warnings);
    warnings.extend(parent_warning);
    warnings.extend(dependency_warnings);
    warnings.extend(compute_task_add_warnings(&requested_context_files, &task));
    warnings.extend(missing_resident_mandate_warning(rt, &task));
    // [ORB-15191] Filed straight into the backlog with no footprint, a
    // live drain admits it before a pilot can prepare one.
    warnings.extend(backlog_footprint_warning(
        &task,
        TaskAutomation(rt).task_pilot_state(),
    ));
    if rt.host().is_human_crew(task.crew.as_deref()) {
        warnings.extend(human_task_format_warnings(&task.description));
    }
    Ok(ScreenedTaskWrite {
        task,
        row: None,
        warnings,
        context_files_unverified: Vec::new(),
        resident_mandate_attachment: None,
    })
}

/// A fixture's screened update under `authority`: the operator's, unless it
/// names an agent or a model.
#[cfg(feature = "test-support")]
pub fn update_task_screened(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    screen: &TaskWriteScreen,
    authority: TaskUpdateAuthority,
    agent: Option<String>,
    model: Option<String>,
) -> Result<ScreenedTaskWrite, OrbitError> {
    update_task_screened_with_note(
        rt,
        id,
        params,
        screen,
        authority,
        TaskUpdateIdentity {
            agent,
            model,
            operator: true,
        },
        None,
    )
}

/// Update a task for an operator surface with an optional status-change note.
pub(crate) fn update_task_screened_with_note(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    screen: &TaskWriteScreen,
    authority: TaskUpdateAuthority,
    identity: TaskUpdateIdentity,
    status_note: Option<String>,
) -> Result<ScreenedTaskWrite, OrbitError> {
    update_task_screened_with_note_observed(
        rt,
        id,
        params,
        screen,
        authority,
        identity,
        (status_note, None),
    )
}

pub(in crate::app::task) fn update_task_screened_with_note_observed(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    screen: &TaskWriteScreen,
    authority: TaskUpdateAuthority,
    identity: TaskUpdateIdentity,
    (status_note, observed_landing): (
        Option<String>,
        Option<Option<super::what_landed::TaskLanding>>,
    ),
) -> Result<ScreenedTaskWrite, OrbitError> {
    write_screened_update(rt, id, params, screen, false, |params| match authority {
        TaskUpdateAuthority::Lifecycle => {
            super::update::update_task_with_identity_and_note_observed(
                rt,
                id,
                params,
                identity,
                status_note,
                observed_landing,
            )
        }
        TaskUpdateAuthority::Forced => {
            super::update::force_update_task_with_identity_and_note_observed(
                rt,
                id,
                params,
                identity,
                status_note,
                observed_landing,
            )
        }
    })
}

/// The `orbit.task.update` write: lifecycle-checked, with the status
/// `note`, and owned by the caller's run for artifact attribution.
pub(crate) fn update_task_screened_for_tool(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    screen: &TaskWriteScreen,
    identity: TaskUpdateIdentity,
    note: Option<String>,
) -> Result<ScreenedTaskWrite, OrbitError> {
    let owner = screen.owner_run_id().map(ToOwned::to_owned);
    write_screened_update(rt, id, params, screen, true, |params| {
        task::update_task_with_owner(rt, id, params, identity, note, owner)
    })
}

/// Apply a resident update with landing evidence read before its audit lock.
pub(in crate::app::task) fn update_task_screened_for_tool_observed(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    screen: &TaskWriteScreen,
    identity: TaskUpdateIdentity,
    note: Option<String>,
    landing: Option<super::what_landed::TaskLanding>,
) -> Result<ScreenedTaskWrite, OrbitError> {
    let owner = screen.owner_run_id().map(ToOwned::to_owned);
    write_screened_update(rt, id, params, screen, true, |params| {
        super::update::update_task_with_owner_observed(
            rt,
            id,
            params,
            identity,
            note,
            owner,
            Some(landing),
        )
    })
}

/// The `orbit.task.update` move into `in-progress`, which starts work
/// and absorbs the write's field edits.
pub(crate) fn start_task_screened(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    screen: &TaskWriteScreen,
    note: Option<String>,
    identity: TaskUpdateIdentity,
) -> Result<ScreenedTaskWrite, OrbitError> {
    let owner = screen.owner_run_id().map(ToOwned::to_owned);
    let operator = identity.is_operator();
    write_screened_update(rt, id, params, screen, true, |params| {
        task::start_task_with_identity_and_crew(
            rt,
            id,
            super::TaskStartRequest {
                note,
                comment: params.comment.clone(),
                agent: identity.agent,
                model: identity.model,
                operator,
                crew_override: params.crew.clone().flatten(),
                plan: params.plan.clone(),
                field_edits: params,
                artifact_owner: owner,
            },
        )
        .map(AppliedTaskUpdate::from)
    })
}

/// Take a task's next approval step for an operator surface, warning
/// with the blockers its latest task-pilot assessment recorded.
///
/// Refuses, without writing the task, while a non-terminal local run
/// lists it in `input.task_ids`. Drain promotion uses
/// `approve_task` and is not covered by this guard.
pub fn approve_task_screened(
    rt: &Run,
    id: &str,
    note: Option<String>,
    comment: Option<String>,
    lands_nothing: Option<String>,
    identity: TaskUpdateIdentity,
) -> Result<ScreenedTaskWrite, OrbitError> {
    let warnings = approval_blocker_warnings(rt.stored(), id)?;
    let task =
        task::approve_task_guarding_run_ownership(rt, id, note, comment, lands_nothing, identity)?;
    Ok(approval_write(rt, task, warnings))
}

/// Dashboard approval preserves an open revision-bound decision.
pub(crate) fn approve_task_dashboard_screened(
    rt: &Run,
    id: &str,
    note: Option<String>,
    comment: Option<String>,
    lands_nothing: Option<String>,
    identity: TaskUpdateIdentity,
) -> Result<ScreenedTaskWrite, OrbitError> {
    let warnings = approval_blocker_warnings(rt.stored(), id)?;
    let task = task::approve_task_for_dashboard(rt, id, note, comment, lands_nothing, identity)?;
    Ok(approval_write(rt, task, warnings))
}

/// Screen an update's replacement selectors, write it with `write`, and
/// collect its warnings, including the task-pilot blockers of a write that
/// approved a proposal.
///
/// With `allow_missing_context` every missing selector becomes a durable
/// creation grant. Otherwise the strict check runs, keeping a selector
/// the task already holds a grant for, granting missing files with existing
/// parents, and relaxing other missing anchors for the owning run. Only
/// the last group is reported as unverified.
fn write_screened_update(
    rt: &Run,
    id: &str,
    mut params: TaskUpdateParams,
    screen: &TaskWriteScreen,
    records_artifact_owner: bool,
    write: impl FnOnce(TaskUpdateParams) -> Result<AppliedTaskUpdate, OrbitError>,
) -> Result<ScreenedTaskWrite, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let writes_coverage = params.upsert_artifacts.iter().any(|artifact| {
        canonical_artifact_path(&artifact.path).ok().as_deref() == Some(COVERAGE_ARTIFACT)
    });
    let mandate_artifact = params.upsert_artifacts.iter().rev().find(|artifact| {
        canonical_artifact_path(&artifact.path).ok().as_deref() == Some(RESIDENT_MANDATE_ARTIFACT)
    });
    let attaches_mandate = mandate_artifact.is_some();
    let mandate_crew = mandate_artifact
        .map(|artifact| TaskResident(rt).resident_crew_from_mandate(&artifact.content))
        .transpose()?
        .flatten();
    let needs_prior_task = params.relations.is_some()
        || params.status == Some(TaskStatus::InProgress)
        || params.tags.is_some()
        || writes_coverage
        || mandate_crew.is_some();
    let stored = if needs_prior_task {
        Some(task::get_task(rt.stored(), id)?)
    } else {
        None
    };
    // Keep the crew change in the same write as the mandate artifact, for
    // the tags the task holds after this write: a replacement tag list
    // wins over the stored one.
    let resident_after_write = match params.tags.clone() {
        Some(tags) => normalize_task_tags(tags),
        None => stored
            .as_ref()
            .map(|task| task.tags.clone())
            .unwrap_or_default(),
    }
    .iter()
    .any(|tag| tag == RESIDENT_TAG);
    if let Some(crew) = mandate_crew
        && resident_after_write
    {
        params.crew = Some(Some(crew));
    }
    if let (Some(relations), Some(stored)) = (params.relations.as_mut(), stored.as_ref()) {
        admit_regression_sites(rt.base(), Some(relations), Some(&stored.relations))?;
    }
    if writes_coverage
        && let Some(stored) = stored.as_ref()
        && let Some(attempt) = TaskAutomation(rt).open_delivery_batch_attempt(id)?
    {
        let own_run = records_artifact_owner
            && TaskAutomation(rt).is_task_own_orbit_run(stored, screen.owner_run_id())?;
        if !own_run {
            let caller = match screen.owner_run_id() {
                Some(run_id) => format!("run '{run_id}'"),
                None => "a caller outside that run".to_string(),
            };
            return Err(OrbitError::PolicyDenied(format!(
                "cannot attach `{COVERAGE_ARTIFACT}` to task '{id}' from {caller}: task \
                     '{id}' owes a delivery batch attempt, and coverage evidence is accepted only \
                     from the task's own Orbit run. Dispatch it with `orbit run ship {id}` (a \
                     singleton run, no drain needed)"
            )));
        }
        check_coverage_identity(&attempt, &params.upsert_artifacts)?;
    }
    let mut context_files_unverified = Vec::new();
    if let Some(candidates) = params.context_files.as_deref() {
        params.context_creation = if screen.allow_missing_context {
            task::authorize_missing_context(rt.base(), candidates)?
        } else {
            let (unverified, authorization) = task::ensure_context_selectors_exist_for_task_write(
                rt.stored(),
                id,
                screen.owner_run_id(),
                candidates,
            )?;
            context_files_unverified = unverified;
            authorization
        };
    }
    let mut warnings = params
        .dependencies
        .as_deref()
        .map(|dependencies| unreadable_dependency_warnings(rt.stored(), dependencies))
        .unwrap_or_default();

    warnings.extend(automatic_creation_warnings(
        &params.context_creation,
        screen,
    ));

    // Only readiness-field writes repeat the footprint warning. Comments
    // and other metadata edits still project the task's readiness, but
    // do not ask the writer to fix an unchanged gap again.
    let updates_readiness = params.status.is_some()
        || params.tags.is_some()
        || params.context_files.is_some()
        || params.complexity.is_some();
    let sets_hold = matches!(params.hold, Some(TaskHoldInput::Set(_)));
    let started_from_other_status = params.status == Some(TaskStatus::InProgress)
        && stored
            .as_ref()
            .is_some_and(|task| task.status != TaskStatus::InProgress);
    let AppliedTaskUpdate {
        mut task,
        mut row,
        approval_warnings,
    } = write(params)?;
    warnings.extend(approval_warnings);
    if stored
        .as_ref()
        .is_some_and(|prior| !prior.tags.iter().any(|tag| tag == RESIDENT_TAG))
    {
        warnings.extend(missing_resident_mandate_warning(rt, &task));
    }
    if sets_hold {
        // The hold is written; a notice nobody can build does not undo it.
        match task_hold_notice(rt.stored(), &task) {
            Ok(notice) => warnings.extend(notice),
            Err(error) => warnings.push(format!(
                "task '{id}' is held, but its running work could not be read: {error}"
            )),
        }
    }
    if updates_readiness {
        warnings.extend(backlog_footprint_warning(
            &task,
            TaskAutomation(rt).task_pilot_state(),
        ));
    }
    if started_from_other_status
        && task.status == TaskStatus::InProgress
        && !TaskAutomation(rt).is_task_own_orbit_run(&task, screen.owner_run_id())?
        && TaskAutomation(rt)
            .open_delivery_batch_attempt(id)?
            .is_some()
    {
        warnings.push(format!(
            "task '{id}' owes a delivery batch attempt: `{COVERAGE_ARTIFACT}` is accepted \
                 only from the task's own Orbit run, so coverage written in an external session \
                 will be refused. Dispatch it with `orbit run ship {id}` (a singleton run, no \
                 drain needed)"
        ));
    }
    let resident_mandate_attachment = attaches_mandate.then(|| {
        let (activated, attachment) = TaskResident(rt).apply_task_mandate_attachment(&task.id);
        if let Some(activated) = activated {
            task = activated;
            // A row captured before activation no longer represents the task.
            row = None;
        }
        warnings.extend(attachment.resident_task_warning(&task.id));
        attachment
    });
    Ok(ScreenedTaskWrite {
        task,
        row,
        warnings,
        context_files_unverified,
        resident_mandate_attachment,
    })
}

/// Compare every `automation-coverage.json` payload's frozen identity against
/// the task's open delivery batch attempt before anything is written.
///
/// Bytes that do not decode as `CoverageEvidence` fall through to the store's
/// path-aware decoder so malformed JSON keeps its exact field and type error.
fn check_coverage_identity(
    attempt: &BatchAttempt,
    artifacts: &[TaskArtifact],
) -> Result<(), OrbitError> {
    for artifact in artifacts {
        if canonical_artifact_path(&artifact.path).ok().as_deref() != Some(COVERAGE_ARTIFACT) {
            continue;
        }
        let Ok(evidence) = serde_json::from_slice::<CoverageEvidence>(&artifact.content) else {
            continue;
        };
        if let Err(mismatch) =
            orbit_automation::delivery::evidence::check_frozen_identity(attempt, &evidence)
        {
            return Err(OrbitError::InvalidInput(format!(
                "{COVERAGE_ARTIFACT} does not match the open delivery batch attempt ({}): \
                 {mismatch}; restore the frozen field from the assigned task's evidence template, \
                 then re-put the corrected file",
                mismatch.reason,
            )));
        }
    }
    Ok(())
}

/// Refuse a `backlog` create that a managed run sends to its own registry,
/// where a drain would start the task unreviewed. A `--root` elsewhere opens
/// its own registry, so a scratch reproduction stays allowed. Host steps
/// that file into the backlog on purpose use the unscreened writes.
fn refuse_live_backlog_create(
    rt: &Base,
    status: Option<TaskStatus>,
    screen: &TaskWriteScreen,
) -> Result<(), OrbitError> {
    let Some(run_id) = screen.owner_run_id() else {
        return Ok(());
    };
    if status != Some(TaskStatus::Backlog)
        || resolve_existing_root_traversal(rt.global_root())
            != resolve_existing_root_traversal(resolve_global_root(rt.env())?)
    {
        return Ok(());
    }
    Err(OrbitError::PolicyDenied(format!(
        "managed run '{run_id}' cannot create a `backlog` task in its own live registry: \
         workspace '{}' at {}, where a drain can start it unreviewed. File it with the \
         `orbit.task.add` tool, which creates it as `proposed`. For a scratch \
         reproduction, use an isolated root: pass the same `--root <scratch-dir>` to \
         `orbit init`, `orbit workspace init` and `orbit task add`",
        rt.workspace_id()?,
        rt.paths().repo_root.display(),
    )))
}

/// Canonicalize and validate the `regression.sites` of `relations`,
/// keeping them on the stored links, and admit each classified
/// `regression_from` link's severity. Sites are always recorded: a
/// malformed or over-limit site, or one outside the workspace, refuses
/// the write.
///
/// A new classified link must rate `regression.severity`. A link the task
/// already holds (`stored`, same culprit) may be re-sent without one and
/// keeps its recorded severity and source; re-sent at its recorded
/// severity it keeps the recorded source unless the write names
/// `operator` or `backfill`. Only finding verification records
/// `verified`.
fn admit_regression_sites(
    rt: &Base,
    relations: Option<&mut Vec<TaskRelation>>,
    stored: Option<&[TaskRelation]>,
) -> Result<(), OrbitError> {
    let Some(relations) = relations else {
        return Ok(());
    };
    let root = &rt.paths().repo_root;
    for relation in relations.iter_mut() {
        let target = relation.target.to_string();
        let is_regression_from = relation.relation_type == TaskRelationType::RegressionFrom;
        let Some(regression) = relation.regression.as_mut() else {
            continue;
        };
        for site in &mut regression.sites {
            let canonical = canonical_selector_in_workspace(site, root).map_err(|error| {
                OrbitError::InvalidInput(format!(
                    "invalid `regression.sites` entry `{site}`: {error}"
                ))
            })?;
            *site = canonical;
        }
        regression
            .validate_sites()
            .map_err(OrbitError::InvalidInput)?;
        if is_regression_from {
            let recorded = stored
                .into_iter()
                .flatten()
                .find(|link| {
                    link.relation_type == TaskRelationType::RegressionFrom
                        && link.target.as_str() == target
                })
                .and_then(|link| link.regression.as_ref());
            admit_regression_severity(regression, recorded, &target)?;
        }
    }
    Ok(())
}

/// A dependency may legitimately be recorded before its target exists
/// here (another workspace or host owns it), so an unreadable one is
/// stored and only warned about, which still surfaces a typo.
fn unreadable_dependency_warnings(rt: &Stored, dependencies: &[String]) -> Vec<String> {
    dependencies
        .iter()
        .filter(|id| task::dependency_task_is_readable(rt, id).is_ok_and(|readable| !readable))
        .map(|id| format!("dependency task '{id}' was not found; recording it anyway"))
        .collect()
}

fn approval_write(rt: &Run, task: Task, mut warnings: Vec<String>) -> ScreenedTaskWrite {
    warnings.extend(backlog_footprint_warning(
        &task,
        TaskAutomation(rt).task_pilot_state(),
    ));
    ScreenedTaskWrite {
        task,
        row: None,
        warnings,
        context_files_unverified: Vec::new(),
        resident_mandate_attachment: None,
    }
}

fn missing_resident_mandate_warning(rt: &Run, task: &Task) -> Option<String> {
    if !task.tags.iter().any(|tag| tag == RESIDENT_TAG) {
        return None;
    }
    match TaskResident(rt).resident_mandate_error(&task.id) {
        Ok(Some(reason)) => Some(format!(
            "task '{}' has the `{RESIDENT_TAG}` tag without a valid `{RESIDENT_MANDATE_ARTIFACT}` \
                 ({reason}); it is not a resident until its mandate is attached",
            task.id
        )),
        Ok(None) => None,
        Err(error) => {
            tracing::warn!(
                task_id = %task.id,
                %error,
                "failed to check resident mandate artifact for task write warning"
            );
            None
        }
    }
}

/// Admit `regression`'s severity against the link's `recorded` payload, if
/// the task already holds one to `target`.
fn admit_regression_severity(
    regression: &mut RegressionClassification,
    recorded: Option<&RegressionClassification>,
    target: &str,
) -> Result<(), OrbitError> {
    if regression.severity_unrated() {
        let recorded = recorded.ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "`regression.severity` is required on a new classified `regression_from` link to `{target}`: rate it critical, high, medium, low or nit"
            ))
        })?;
        regression.severity = recorded.severity;
        regression.severity_source = recorded.severity_source;
        return Ok(());
    }
    let same_severity = recorded.is_some_and(|recorded| recorded.severity == regression.severity);
    let recorded_verified =
        recorded.is_some_and(|recorded| recorded.severity_source == SeveritySource::Verified);
    match regression.severity_source {
        SeveritySource::Operator | SeveritySource::Backfill => {}
        SeveritySource::Verified if same_severity && recorded_verified => {}
        SeveritySource::Verified => {
            return Err(OrbitError::InvalidInput(format!(
                "`regression.severity_source` verified on the `regression_from` link to `{target}` is recorded only by finding verification; rate it as the filer or name `operator`"
            )));
        }
        SeveritySource::Filer | SeveritySource::Default => {
            if let Some(recorded) = recorded.filter(|_| same_severity) {
                regression.severity_source = recorded.severity_source;
            }
        }
    }
    Ok(())
}

fn automatic_creation_warnings(
    authorization: &ContextCreationAuthorization,
    screen: &TaskWriteScreen,
) -> Vec<String> {
    if screen.allow_missing_context {
        return Vec::new();
    }
    authorization
        .authorized()
        .iter()
        .map(|selector| {
            format!(
                "selector `{selector}` does not exist; recording creation intent \
             because its parent directory exists"
            )
        })
        .collect()
}

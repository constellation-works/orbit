//! `resident.default_rights`: revisioned policy, widening-rule gate, and
//! mandate grants from the key.
//!
//! Setting or widening `resident.default_rights` follows the same widening
//! rule as `orbit.resident.grant`: it applies immediately only for the human at
//! a terminal (`operator`). Any other caller changes nothing in `config.toml`
//! and raises one `resident_authority` decision request on a `someday` holder
//! task tagged `resident-default-rights`, which only a human may answer.
//! Narrowing applies immediately for any caller that may write the key.
//!
//! Each accepted change updates `resident-default-rights.json` in the target
//! config root under the config file's write lock, recording the configuration
//! revision and the authorizing human (`set_by`). Opening a seat's mandate
//! from the key reads the effective config and its supplying layer's record
//! and writes `via: default_rights` with that revision and human (or leaves the
//! mandate observe-only when the key is empty).

use chrono::{DateTime, Utc};
use orbit_common::fs::io::{atomic_write_text, open_read_only_no_follow};
use orbit_common::security::redaction::redact_home_dir;
use orbit_common::{DecisionRefusalCode, Env, OrbitError};
use orbit_config::{
    ConfigRoots, ConfigScope, ConfigStore, ConfigValueSourceKind, WorkspaceInitMode,
    load_effective_config,
};
use orbit_types::identity::is_automation_actor;
use orbit_types::task::{
    DecisionBinding, DecisionGate, DecisionRequest, DecisionRequestState, RESIDENT_AUTHORITY_GRANT,
    RESIDENT_AUTHORITY_REJECT, Task, TaskStatus,
};
use orbit_types::workflow::{
    RESIDENT_DEFAULT_RIGHTS_TASK_TAG, RESIDENT_TAG, RESIDENT_VIA_DEFAULT_RIGHTS,
    RESIDENT_VIA_NARROWING, RESIDENT_VIA_OPERATOR, ResidentAuthorityChange, ResidentAuthorityEntry,
    ResidentDefaultRightsRequest, ResidentGrantRequest, ResidentRelay, ResidentRight,
    canonical_rights,
};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::{Path, PathBuf};

use super::grant::{
    ResidentGrantCaller, ResidentGrantOutcome, append_resident_authority_change,
    ensure_grantable_workspaces, grant_mandate_ended, names, read_authority,
};
use super::resident_mandate_from_artifact;
use crate::app::task;
use crate::app::task::{TaskAddParams, TaskRecordUpdateParams, TaskRecords};
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::{ActorIdentity, Core};

/// Configuration key this module governs.
pub(crate) const RESIDENT_DEFAULT_RIGHTS_KEY: &str = "resident.default_rights";

/// Schema identifier of `resident-default-rights.json`.
const DEFAULT_RIGHTS_RECORD_SCHEMA: &str = "resident.default_rights/v1";

/// Witness file stored beside `config.toml` in the global or workspace root.
const DEFAULT_RIGHTS_RECORD_FILE: &str = "resident-default-rights.json";

/// Title of the workspace `someday` holder task carrying `resident_authority`
/// requests for `resident.default_rights`.
const DEFAULT_RIGHTS_HOLDER_TITLE: &str = "Resident default_rights authority";

/// `raised_by` mechanism for `resident.default_rights` grant requests.
const DEFAULT_RIGHTS_MECHANISM: &str = "resident_default_rights";

/// Persistent record of `resident.default_rights` in one config root, updated
/// atomically under the matching `config.toml` write lock.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ResidentDefaultRightsRecord {
    pub(crate) schema: String,
    pub(crate) revision: u64,
    #[serde(default)]
    pub(crate) rights: Vec<ResidentRight>,
    pub(crate) by: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) set_by: Option<String>,
    pub(crate) via: String,
    pub(crate) at: DateTime<Utc>,
}

/// Prepared update to `resident-default-rights.json` and the workspace holder
/// task for an admitted `resident.default_rights` edit.
#[derive(Debug, Clone)]
pub(crate) struct DefaultRightsCommit {
    scope: ConfigScope,
    record_path: PathBuf,
    record: ResidentDefaultRightsRecord,
    added: Vec<ResidentRight>,
    removed: Vec<ResidentRight>,
}

/// Decision made for a `resident.default_rights` config write inside the
/// config file lock.
#[derive(Debug, Clone)]
pub(crate) enum DefaultRightsWritePlan {
    /// Widening or narrowing is admitted; commit `config.toml` and this record.
    Apply(DefaultRightsCommit),
    /// Non-operator widening: abort the `config.toml` write and raise/reuse a
    /// `resident_authority` decision request.
    RaiseRequest {
        scope: ConfigScope,
        init_mode: WorkspaceInitMode,
        config_revision: u64,
        added: Vec<ResidentRight>,
        target_rights: Vec<ResidentRight>,
        writer: String,
    },
}

/// Inputs required to plan a `resident.default_rights` config change.
pub(crate) struct DefaultRightsPlanInput<'a> {
    pub(crate) env: &'a Env,
    pub(crate) roots: &'a ConfigRoots,
    pub(crate) actor: &'a ActorIdentity,
    pub(crate) scope: ConfigScope,
    pub(crate) init_mode: WorkspaceInitMode,
    pub(crate) before_rights: &'a [ResidentRight],
    /// The target file's own rights before the edit (an unset key reads `[]`),
    /// as opposed to `before_rights`, which is the effective value.
    pub(crate) before_layer_rights: &'a [ResidentRight],
    pub(crate) after_effective_rights: &'a [ResidentRight],
    pub(crate) after_layer_rights: &'a [ResidentRight],
}

/// Verified `resident.default_rights` ready to grant to a seat's shift.
pub(super) struct AuthorizedDefaultRights {
    pub(super) rights: Vec<ResidentRight>,
    pub(super) human_setter: String,
    pub(super) config_revision: u64,
}

/// Reads and applies `resident.default_rights` on one runtime.
pub(super) struct DefaultRightsGrant<'a>(pub(super) &'a Run);

impl DefaultRightsGrant<'_> {
    /// Read and verify the effective `resident.default_rights` policy. Returns
    /// `Ok(None)` when empty (observe-only), or `Err(PolicyDenied)` when
    /// non-empty without a verified human-authored witness record.
    pub(super) fn read_authorized(&self) -> Result<Option<AuthorizedDefaultRights>, OrbitError> {
        let rt = self.0;
        let roots = ConfigRoots::new(rt.base().global_root(), rt.base().shared_root());
        let effective = load_effective_config(rt.base().env(), &roots)?;
        let configured_rights = effective
            .value_for(RESIDENT_DEFAULT_RIGHTS_KEY)
            .map(serde_json::from_value::<Vec<ResidentRight>>)
            .transpose()
            .map_err(|error| {
                OrbitError::Execution(format!(
                    "invalid {RESIDENT_DEFAULT_RIGHTS_KEY} value: {error}"
                ))
            })?
            .map(|rights| canonical_rights(&rights))
            .unwrap_or_default();
        if configured_rights.is_empty() {
            return Ok(None);
        }

        let source_kind = effective
            .values()
            .iter()
            .find(|entry| entry.key == RESIDENT_DEFAULT_RIGHTS_KEY)
            .map(|entry| entry.source.kind())
            .unwrap_or(ConfigValueSourceKind::BuiltIn);
        let record_path = match source_kind {
            ConfigValueSourceKind::Workspace => {
                record_path_for_scope(&roots, ConfigScope::Workspace)
            }
            ConfigValueSourceKind::Global => record_path_for_scope(&roots, ConfigScope::Global),
            ConfigValueSourceKind::Environment | ConfigValueSourceKind::BuiltIn => {
                return Err(OrbitError::PolicyDenied(
                    "resident.default_rights has no recorded human authorization".into(),
                ));
            }
        };
        let record = read_record(&record_path)?;
        let Some(human_setter) = record
            .set_by
            .as_deref()
            .map(str::trim)
            .filter(|setter| !setter.is_empty() && !is_automation_actor(setter))
        else {
            return Err(OrbitError::PolicyDenied(
                "resident.default_rights has no recorded human setter; set it as the operator at a terminal or answer its resident_authority request"
                    .into(),
            ));
        };
        if record.revision == 0
            || configured_rights
                .iter()
                .any(|right| !record.rights.contains(right))
        {
            return Err(OrbitError::PolicyDenied(
                "resident.default_rights contains unrecorded rights; set or grant it through Orbit as the operator before opening a seat"
                    .into(),
            ));
        }
        Ok(Some(AuthorizedDefaultRights {
            rights: configured_rights,
            human_setter: human_setter.to_string(),
            config_revision: record.revision,
        }))
    }

    pub(super) fn grant(&self, task_id: &str) -> Result<ResidentGrantOutcome, OrbitError> {
        let rt = self.0;
        rt.stored().ensure_coordination_task_write_permitted()?;
        let task_id = task_id.trim().to_string();
        let mut outcome = None;
        rt.stored().stores()
            .tasks()
            .with_task_write_lock(&task_id, &mut || {
                let task = task::get_task(rt.stored(), &task_id)?;
                if !task.tags.iter().any(|tag| tag == RESIDENT_TAG) {
                    return Err(OrbitError::InvalidInput(format!(
                        "task {task_id} is not a resident mandate: tag it `{RESIDENT_TAG}` and attach resident/mandate.json"
                    )));
                }
                let history = task::get_task_history(rt.stored(), &task_id)?;
                let authority = read_authority(&history)?;
                if grant_mandate_ended(task.status, &history)? {
                    return Err(OrbitError::PolicyDenied(format!(
                        "task {task_id} has an ended mandate and takes no grant"
                    )));
                }
                let mandate = resident_mandate_from_artifact(rt, &task_id)?.map_err(|reason| {
                    OrbitError::InvalidInput(format!("the mandate is not usable: {reason}"))
                })?;

                let Some(authorized) = self.read_authorized()? else {
                    outcome = Some(ResidentGrantOutcome {
                        outcome: "unchanged",
                        authority,
                        request: None,
                        deduplicated: false,
                    });
                    return Ok(());
                };

                ensure_grantable_workspaces(rt.stored(), &mandate, &mandate.workspaces)?;
                let add: Vec<ResidentRight> = authorized
                    .rights
                    .iter()
                    .copied()
                    .filter(|right| !authority.holds(*right))
                    .collect();
                let workspaces: Vec<String> = mandate
                    .workspaces
                    .iter()
                    .filter(|workspace| !authority.covers(workspace))
                    .cloned()
                    .collect();
                if add.is_empty() && workspaces.is_empty() {
                    outcome = Some(ResidentGrantOutcome {
                        outcome: "unchanged",
                        authority,
                        request: None,
                        deduplicated: false,
                    });
                    return Ok(());
                }
                let entry = ResidentAuthorityEntry {
                    revision: authority.revision + 1,
                    at: Utc::now(),
                    by: authorized.human_setter,
                    via: RESIDENT_VIA_DEFAULT_RIGHTS.to_string(),
                    added: add,
                    workspaces_added: workspaces,
                    config_revision: Some(authorized.config_revision),
                    ..Default::default()
                };
                let authority = append_resident_authority_change(
                    rt.stored(),
                    &task_id,
                    &authority,
                    entry,
                    None,
                )?;
                outcome = Some(ResidentGrantOutcome {
                    outcome: "granted",
                    authority,
                    request: None,
                    deduplicated: false,
                });
                Ok(())
            })?;
        outcome.ok_or_else(|| {
            OrbitError::Execution(format!("the grant on task {task_id} was not recorded"))
        })
    }
}

/// Inspect a staged `resident.default_rights` change under the config write
/// lock and decide whether it applies immediately or must raise a
/// `resident_authority` request.
pub(crate) fn plan_default_rights_change(
    caller: &ResidentGrantCaller,
    input: DefaultRightsPlanInput<'_>,
) -> Result<DefaultRightsWritePlan, OrbitError> {
    let before = canonical_rights(input.before_rights);
    let after_effective = canonical_rights(input.after_effective_rights);
    let after_layer = canonical_rights(input.after_layer_rights);
    let before_layer = canonical_rights(input.before_layer_rights);
    let added: Vec<ResidentRight> = after_effective
        .iter()
        .copied()
        .filter(|right| !before.contains(right))
        .collect();
    // Rights the edit newly writes into the target file. A right already
    // effective from the global file still counts: pinning it in the workspace
    // file would outlive a later narrowing of the global key and, by copying the
    // global witness, record it as human-authorized.
    let layer_added: Vec<ResidentRight> = after_layer
        .iter()
        .copied()
        .filter(|right| !before_layer.contains(right))
        .collect();
    let requested: Vec<ResidentRight> = canonical_rights(
        &added
            .iter()
            .chain(layer_added.iter())
            .copied()
            .collect::<Vec<_>>(),
    );
    let removed: Vec<ResidentRight> = before
        .iter()
        .copied()
        .filter(|right| !after_effective.contains(right))
        .collect();
    let operator = caller.is_native_operator(input.env);
    let writer = resolve_writer(input.actor, caller, operator)?;
    let record_path = record_path_for_scope(input.roots, input.scope);
    let existing = read_record(&record_path)?;

    if !requested.is_empty() && !operator {
        return Ok(DefaultRightsWritePlan::RaiseRequest {
            scope: input.scope,
            init_mode: input.init_mode,
            config_revision: existing.revision,
            added: requested,
            target_rights: after_effective,
            writer,
        });
    }

    let via = if !added.is_empty() || (removed.is_empty() && operator) {
        RESIDENT_VIA_OPERATOR
    } else {
        RESIDENT_VIA_NARROWING
    };
    let set_by = if operator {
        Some(writer.clone())
    } else if existing.set_by.is_some() {
        existing.set_by.clone()
    } else if input.scope == ConfigScope::Workspace {
        read_record(&record_path_for_scope(input.roots, ConfigScope::Global))?.set_by
    } else {
        None
    };

    let record = ResidentDefaultRightsRecord {
        schema: DEFAULT_RIGHTS_RECORD_SCHEMA.to_string(),
        revision: existing.revision + 1,
        rights: after_layer,
        by: writer,
        set_by,
        via: via.to_string(),
        at: Utc::now(),
    };
    Ok(DefaultRightsWritePlan::Apply(DefaultRightsCommit {
        scope: input.scope,
        record_path,
        record,
        added,
        removed,
    }))
}

/// Persist `resident-default-rights.json` while the `config.toml` write lock is
/// still held.
pub(crate) fn save_default_rights_record(commit: &DefaultRightsCommit) -> Result<(), OrbitError> {
    write_record(&commit.record_path, &commit.record)
}

/// Synchronize any open `resident-default-rights` holder task after `config.toml`
/// and `resident-default-rights.json` have been committed and the config lock
/// released, superseding stale open requests.
pub(crate) fn sync_default_rights_holder_after_commit(core: &Core, commit: &DefaultRightsCommit) {
    let rt = match core.stored() {
        Ok(stored) => stored,
        Err(error) => {
            tracing::warn!(%error,"failed to open default rights holder store");
            return;
        }
    };
    if rt.ensure_coordination_task_write_permitted().is_err() {
        return;
    }
    let Ok(Some(holder)) = default_rights_holder(core, false) else {
        return;
    };
    if let Err(error) = rt
        .stores()
        .tasks()
        .with_task_write_lock(&holder.id, &mut || {
            let history = task::get_task_history(rt, &holder.id)?;
            let holder_authority = read_authority(&history)?;
            let entry = ResidentAuthorityEntry {
                revision: holder_authority.revision + 1,
                at: commit.record.at,
                by: commit.record.by.clone(),
                via: commit.record.via.clone(),
                added: commit.added.clone(),
                removed: commit.removed.clone(),
                config_revision: Some(commit.record.revision),
                ..Default::default()
            };
            let change = ResidentAuthorityChange {
                entry,
                rights: commit.record.rights.clone(),
                workspaces: Vec::new(),
            };
            rt.stores().task_records().update(
                &holder.id,
                TaskRecordUpdateParams {
                    actor: commit.record.by.clone(),
                    append_history: vec![change.history_entry()],
                    ..Default::default()
                },
            )?;
            Ok(())
        })
    {
        tracing::warn!(
            scope = commit.scope.label(),
            %error,
            "failed to record default_rights revision on holder task"
        );
    }
}

/// Raise, or reuse an identical open, `resident_authority` decision request for
/// `resident.default_rights`. Caller holds neither the config lock nor the task
/// lock.
pub(crate) fn raise_default_rights_grant_request(
    core: &Core,
    caller: &ResidentGrantCaller,
    plan: DefaultRightsWritePlan,
) -> Result<(DecisionRequest, bool), OrbitError> {
    let rt = core.run()?;
    let DefaultRightsWritePlan::RaiseRequest {
        scope,
        init_mode,
        config_revision,
        added,
        target_rights,
        writer,
    } = plan
    else {
        return Err(OrbitError::Execution(
            "raise_default_rights_grant_request called with non-request plan".into(),
        ));
    };
    rt.stored().ensure_coordination_task_write_permitted()?;
    let init_str = match init_mode {
        WorkspaceInitMode::RequireExisting => None,
        WorkspaceInitMode::SeedFromGlobal => Some("seed-from-global"),
        WorkspaceInitMode::Fresh => Some("fresh"),
    };
    let lock = rt
        .base()
        .paths()
        .orbit_dir
        .join("resident-default-rights-raise");
    let mut raised = None;
    orbit_common::fs::io::with_exclusive_file_lock(
        &lock,
        "resident default_rights grant raise",
        || -> Result<(), OrbitError> {
            let holder = default_rights_holder(core, true)?.ok_or_else(|| {
                OrbitError::Execution(
                    "no holder task for resident.default_rights grant requests".into(),
                )
            })?;
            rt.stored()
                .stores()
                .tasks()
                .with_task_write_lock(&holder.id, &mut || {
                    let existing = task::get_task_decision_requests(rt, &holder.id)?
                        .into_iter()
                        .find(|request| {
                            request.gate == DecisionGate::ResidentAuthority
                                && request.state == DecisionRequestState::Open
                                && request.resident_grant.as_ref().is_some_and(|grant| {
                                    grant.asks_for_default_rights(
                                        scope.label(),
                                        config_revision,
                                        &target_rights,
                                        init_str,
                                    )
                                })
                        });
                    if let Some(existing) = existing {
                        raised = Some((existing, true));
                        return Ok(());
                    }
                    let holder_history = task::get_task_history(rt.stored(), &holder.id)?;
                    let holder_authority = read_authority(&holder_history)?;
                    let summary = if target_rights.len() == added.len()
                        || target_rights.iter().all(|r| added.contains(r))
                    {
                        format!(
                            "Grant {} in {} ({} config)?",
                            names(&added),
                            RESIDENT_DEFAULT_RIGHTS_KEY,
                            scope.label(),
                        )
                    } else {
                        format!(
                            "Set {} ({} config) to {} (adds {})?",
                            RESIDENT_DEFAULT_RIGHTS_KEY,
                            scope.label(),
                            names(&target_rights),
                            names(&added),
                        )
                    };
                    let relay = ResidentRelay {
                        by: writer.clone(),
                        crew: caller.orchestrator.clone(),
                        model: caller.model.clone(),
                        session_id: caller.session.origin_session_id.clone(),
                    };
                    let request = DecisionRequest::new(
                        holder.id.clone(),
                        DecisionGate::ResidentAuthority,
                        DecisionGate::resident_authority_answers(),
                        DecisionBinding::ResidentAuthority {
                            revision: holder_authority.revision,
                        },
                        DEFAULT_RIGHTS_MECHANISM.to_string(),
                        Utc::now(),
                    )
                    .with_summary(summary, None)
                    .with_topic_and_filer(None, writer.clone())
                    .with_category(&rt.base().workspace_id()?)
                    .with_resident_grant(ResidentGrantRequest {
                        rights: added.clone(),
                        workspaces: Vec::new(),
                        quote: String::new(),
                        relay,
                        default_rights: Some(ResidentDefaultRightsRequest {
                            scope: scope.label().to_string(),
                            config_revision,
                            target_rights: target_rights.clone(),
                            init: init_str.map(str::to_string),
                        }),
                    });
                    rt.stored().stores().task_records().update(
                        &holder.id,
                        TaskRecordUpdateParams {
                            actor: writer.clone(),
                            append_history: vec![request.history_entry(&writer)],
                            ..Default::default()
                        },
                    )?;
                    let stored = task::get_task_decision_requests(rt, &holder.id)?
                        .into_iter()
                        .find(|candidate| candidate.id == request.id)
                        .unwrap_or(request);
                    raised = Some((stored, false));
                    Ok(())
                })
        },
    )?;
    raised.ok_or_else(|| {
        OrbitError::Execution(
            "the grant request for resident.default_rights was not recorded".into(),
        )
    })
}

/// Apply a human's answer to a `resident_authority` request targeting
/// `resident.default_rights`. Caller holds the holder task's write lock.
pub(super) fn apply_default_rights_grant_answer(
    rt: &Stored,
    request: &DecisionRequest,
    grant: &ResidentGrantRequest,
    default_rights: &ResidentDefaultRightsRequest,
    answer_id: &str,
    actor_label: &str,
) -> Result<(), OrbitError> {
    let not_applicable = |why: String| {
        OrbitError::decision_refused(
            DecisionRefusalCode::AnswerNotApplicable,
            format!("{why}; nothing was applied and the request stays open"),
        )
    };
    match answer_id {
        RESIDENT_AUTHORITY_REJECT => return Ok(()),
        RESIDENT_AUTHORITY_GRANT => {}
        other => {
            return Err(OrbitError::decision_refused(
                DecisionRefusalCode::AnswerNotAllowed,
                format!("`{other}` is not a grant answer; nothing was applied"),
            ));
        }
    }
    if is_automation_actor(actor_label) {
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::CallerNotAllowed,
            format!("a resident grant is the human's; `{actor_label}` is automation"),
        ));
    }
    let task_id = request.task_id.as_str();
    let task = task::get_task(rt, task_id)?;
    if task.status.is_terminal() {
        return Err(not_applicable(format!(
            "holder task {task_id} is closed ({})",
            task.status
        )));
    }
    let history = task::get_task_history(rt, task_id)?;
    let authority = read_authority(&history)?;
    let DecisionBinding::ResidentAuthority { revision } = request.binding else {
        return Err(not_applicable(format!(
            "decision request `{}` is not bound to an authority revision",
            request.id
        )));
    };
    if revision != authority.revision {
        return Err(OrbitError::decision_refused(
            DecisionRefusalCode::RequestSuperseded,
            format!(
                "resident.default_rights changed since decision request `{}` was raised; nothing was applied",
                request.id
            ),
        ));
    }
    let scope = match default_rights.scope.as_str() {
        "global" => ConfigScope::Global,
        "workspace" => ConfigScope::Workspace,
        other => {
            return Err(not_applicable(format!(
                "decision request `{}` names unknown config scope `{other}`",
                request.id
            )));
        }
    };
    let init_mode = match default_rights.init.as_deref() {
        None | Some("") | Some("require-existing") => WorkspaceInitMode::RequireExisting,
        Some("seed-from-global") => WorkspaceInitMode::SeedFromGlobal,
        Some("fresh") => WorkspaceInitMode::Fresh,
        Some(other) => {
            return Err(not_applicable(format!(
                "decision request `{}` names unknown workspace init policy `{other}`",
                request.id
            )));
        }
    };

    let config_path = match scope {
        ConfigScope::Global => rt.base().global_root().join("config.toml"),
        ConfigScope::Workspace => rt.base().shared_root().join("config.toml"),
    };
    let global_config_path = rt.base().global_root().join("config.toml");
    let roots = ConfigRoots::new(rt.base().global_root(), rt.base().shared_root());
    let record_path = record_path_for_scope(&roots, scope);
    let target_rights = canonical_rights(&default_rights.target_rights);
    let literal = toml::Value::Array(
        target_rights
            .iter()
            .map(|right| toml::Value::String(right.as_str().to_string()))
            .collect(),
    )
    .to_string();

    let mut new_record_rev = None;
    ConfigStore::with_write_lock(&config_path, || {
        let existing = read_record(&record_path)?;
        if existing.revision != default_rights.config_revision {
            return Err(OrbitError::decision_refused(
                DecisionRefusalCode::RequestSuperseded,
                format!(
                    "resident.default_rights changed since decision request `{}` was raised; nothing was applied",
                    request.id
                ),
            ));
        }
        let env = rt.base().env();
        let mut store = match scope {
            ConfigScope::Global => {
                ConfigStore::open(env, ConfigScope::Global, config_path.clone())?
            }
            ConfigScope::Workspace => ConfigStore::open_for_workspace_set(
                env,
                config_path.clone(),
                &global_config_path,
                init_mode,
            )?,
        };
        store.set_value(RESIDENT_DEFAULT_RIGHTS_KEY, &literal)?;
        match scope {
            ConfigScope::Global => {
                store.validate()?;
                store.validate_global_for_set(
                    RESIDENT_DEFAULT_RIGHTS_KEY,
                    &rt.base().shared_root(),
                )?;
            }
            ConfigScope::Workspace => {
                store.validate_workspace_for_set(
                    RESIDENT_DEFAULT_RIGHTS_KEY,
                    &rt.base().global_root(),
                )?;
            }
        }
        store.save()?;
        let new_revision = existing.revision + 1;
        let record = ResidentDefaultRightsRecord {
            schema: DEFAULT_RIGHTS_RECORD_SCHEMA.to_string(),
            revision: new_revision,
            rights: target_rights.clone(),
            by: actor_label.to_string(),
            set_by: Some(actor_label.to_string()),
            via: format!("decision:{}", request.id),
            at: Utc::now(),
        };
        write_record(&record_path, &record)?;
        new_record_rev = Some(new_revision);
        Ok(())
    })?;

    let entry = ResidentAuthorityEntry {
        revision: authority.revision + 1,
        at: Utc::now(),
        by: actor_label.to_string(),
        via: format!("decision:{}", request.id),
        added: grant.rights.clone(),
        quote: (!grant.quote.trim().is_empty()).then(|| grant.quote.clone()),
        relay: Some(grant.relay.clone()),
        config_revision: new_record_rev,
        ..Default::default()
    };
    let change = ResidentAuthorityChange {
        entry,
        rights: target_rights,
        workspaces: Vec::new(),
    };
    rt.stores().task_records().update(
        task_id,
        TaskRecordUpdateParams {
            actor: actor_label.to_string(),
            append_history: vec![change.history_entry()],
            ..Default::default()
        },
    )?;
    Ok(())
}

/// Grant a seat's mandate (`task_id`) the rights currently configured in
/// `resident.default_rights`.
///
/// When `resident.default_rights` is empty, the mandate receives no rights and
/// stays observe-only. When non-empty, the supplying config layer's verified
/// `resident-default-rights.json` record must authorize every right with a
/// human setter; the mandate's authority entry records `via: default_rights`,
/// `config_revision`, and `by` equal to that human.
#[cfg(feature = "test-support")]
pub fn grant_resident_authority_from_default_rights(
    core: &Core,
    task_id: &str,
) -> Result<ResidentGrantOutcome, OrbitError> {
    DefaultRightsGrant(core.run()?).grant(task_id)
}

fn record_path_for_scope(roots: &ConfigRoots, scope: ConfigScope) -> PathBuf {
    match scope {
        ConfigScope::Global => roots.global().join(DEFAULT_RIGHTS_RECORD_FILE),
        ConfigScope::Workspace => roots.workspace().join(DEFAULT_RIGHTS_RECORD_FILE),
    }
}

fn read_record(path: &Path) -> Result<ResidentDefaultRightsRecord, OrbitError> {
    let mut raw = String::new();
    match open_read_only_no_follow(path).and_then(|mut file| file.read_to_string(&mut raw)) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ResidentDefaultRightsRecord {
                schema: DEFAULT_RIGHTS_RECORD_SCHEMA.to_string(),
                ..Default::default()
            });
        }
        Err(error) => {
            return Err(OrbitError::Io(format!(
                "failed to read '{}': {error}",
                redact_home_dir(&path.display().to_string())
            )));
        }
    }
    let record: ResidentDefaultRightsRecord = serde_json::from_str(&raw).map_err(|error| {
        OrbitError::Execution(format!(
            "invalid resident.default_rights record '{}': {error}",
            redact_home_dir(&path.display().to_string())
        ))
    })?;
    if record.schema != DEFAULT_RIGHTS_RECORD_SCHEMA {
        return Err(OrbitError::Execution(format!(
            "unsupported resident.default_rights record schema '{}' in '{}'",
            record.schema,
            redact_home_dir(&path.display().to_string())
        )));
    }
    Ok(record)
}

fn write_record(path: &Path, record: &ResidentDefaultRightsRecord) -> Result<(), OrbitError> {
    let content = serde_json::to_string_pretty(record).map_err(|error| {
        OrbitError::Execution(format!("serialize resident.default_rights record: {error}"))
    })?;
    atomic_write_text(path, &format!("{content}\n")).map_err(|error| {
        OrbitError::Io(format!(
            "failed to write '{}': {error}",
            redact_home_dir(&path.display().to_string())
        ))
    })
}

fn resolve_writer(
    actor: &ActorIdentity,
    caller: &ResidentGrantCaller,
    operator: bool,
) -> Result<String, OrbitError> {
    let writer = actor.resolve_write_label(caller.agent.as_deref(), caller.model.as_deref())?;
    if operator && writer == "unknown" {
        Ok("operator".to_string())
    } else {
        Ok(writer)
    }
}

fn default_rights_holder(core: &Core, create: bool) -> Result<Option<Task>, OrbitError> {
    let rt = core.run()?;
    let found = task::list_task_metadata(rt.stored())?
        .into_iter()
        .find(|task| {
            !task.status.is_terminal()
                && task.title == DEFAULT_RIGHTS_HOLDER_TITLE
                && task
                    .tags
                    .iter()
                    .any(|tag| tag == RESIDENT_DEFAULT_RIGHTS_TASK_TAG)
        });
    if found.is_some() || !create {
        return Ok(found);
    }
    let task = task::add_task(
        rt,
        TaskAddParams {
            title: DEFAULT_RIGHTS_HOLDER_TITLE.to_string(),
            description: format!(
                "Holds `resident_authority` decision requests raised when a caller other than the \
                 human at a terminal asks to set or widen `{RESIDENT_DEFAULT_RIGHTS_KEY}`. \
                 Answer open requests with `orbit decision answer <id> grant|reject` or from the \
                 dashboard; raising a request changes nothing in config.toml until answered. \
                 This task is `someday` so no agent picks it up."
            ),
            acceptance_criteria: vec![format!(
                "Every open resident_authority request for `{RESIDENT_DEFAULT_RIGHTS_KEY}` is answered by a human or superseded"
            )],
            tags: vec![RESIDENT_DEFAULT_RIGHTS_TASK_TAG.to_string()],
            status: Some(TaskStatus::Someday),
            system_created: true,
            ..TaskAddParams::default()
        },
    )?;
    Ok(Some(task))
}

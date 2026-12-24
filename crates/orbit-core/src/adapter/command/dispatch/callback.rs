//! The plugin callback boundary: which Orbit tools a plugin backend's child
//! may reach, and the provenance its calls are audited with.

use orbit_common::{EnvSnapshot, OrbitError};
use orbit_store::Store;
use orbit_tools::ProcSpawnBudget;
use orbit_tools::plugin::{
    CallbackResolution, PluginCallbackIdentity, resolve_plugin_callback_session,
};
use orbit_types::plugin::{InstalledPlugin, PluginGrant, PluginProvenance};
use orbit_types::task::DecisionApplyProvenance;
use orbit_types::workflow::{ActivityToolDenyPolicy, ActivityToolPolicyMode};
use std::cell::RefCell;
use std::ffi::OsStr;
use std::path::Path;

use crate::runtime::plugin::cache::load_installed_plugin;
use crate::runtime::plugin::grants::verify_install_path;
use crate::unit::store_opener::StoreOpener;

thread_local! {
    static CALLBACK_PLUGIN_PROVENANCE: RefCell<Option<CallbackAttribution>> =
        const { RefCell::new(None) };
    static DECISION_APPLY_ATTRIBUTION: RefCell<Option<DecisionApplyProvenance>> =
        const { RefCell::new(None) };
}

/// What a plugin callback's audit row is attributed to: the plugin, and the
/// human answer its spawning apply step ran under, if any.
pub(super) struct CallbackAttribution {
    pub(super) plugin: PluginProvenance,
    pub(super) decision: Option<DecisionApplyProvenance>,
}

/// A managed agent's activity tool policy, as its inherited envelope states it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ActivityToolPolicyEnv {
    /// Legacy `ORBIT_ACTIVITY_TOOLS` allowlist; empty means unrestricted.
    pub(crate) allowed_tools: Vec<String>,
    /// Deny-mode disallow list; `None` in allowlist mode.
    pub(crate) deny_policy: Option<ActivityToolDenyPolicy>,
}

/// Puts back the attribution a thread held before a decision apply. Dropping
/// it restores on every exit from the apply call, including an unwind, so a
/// panicking apply cannot leave its human answer on the thread for the next
/// unrelated dispatch to read.
struct DecisionAttributionRestore {
    outer_callback: Option<CallbackAttribution>,
    outer: Option<DecisionApplyProvenance>,
}

impl Drop for DecisionAttributionRestore {
    fn drop(&mut self) {
        DECISION_APPLY_ATTRIBUTION.with(|cell| *cell.borrow_mut() = self.outer.take());
        CALLBACK_PLUGIN_PROVENANCE.with(|cell| *cell.borrow_mut() = self.outer_callback.take());
    }
}

/// Run `f`, a plugin decision request's apply call, with its audit row
/// attributed to `decision`. The attribution this thread held before is
/// restored after, even if `f` panics, so a call nested in another dispatch
/// leaves that dispatch's attribution as it found it.
pub(crate) fn with_decision_apply_attribution<T>(
    decision: DecisionApplyProvenance,
    f: impl FnOnce() -> T,
) -> T {
    let _restore = DecisionAttributionRestore {
        outer_callback: CALLBACK_PLUGIN_PROVENANCE.with(|cell| cell.replace(None)),
        outer: DECISION_APPLY_ATTRIBUTION.with(|cell| cell.replace(Some(decision))),
    };
    f()
}

/// The decision apply step the current dispatch runs for, if any.
pub(super) fn current_decision_apply_attribution() -> Option<DecisionApplyProvenance> {
    DECISION_APPLY_ATTRIBUTION.with(|cell| cell.borrow().clone())
}

/// A process launched as a plugin backend reaches Orbit only through
/// `orbit tool run` or MCP `tools/call`, and only for tools in that plugin's
/// recorded `permissions.orbit_tools` once the host has granted `orbit_tools`.
/// Identity is the host-issued session record the backend inherits as an open
/// descriptor — not `ORBIT_PLUGIN` — and a confined descendant carrying no
/// session is refused rather than dispatched as a local caller. Anything else
/// is refused before the tool runs; a missing install, missing grant,
/// unloadable manifest, or a row whose install path is not one this host
/// installed refuses everything.
pub(super) fn enforce_plugin_callback_allowlist(
    process_env: &orbit_common::EnvSnapshot,
    global_root: &Path,
    plugins: &Store,
    name: &str,
) -> Result<(), OrbitError> {
    apply_callback_resolution(
        resolve_plugin_callback_session(process_env, global_root)?,
        global_root,
        |plugin| {
            plugins
                .read()
                .and_then(|snapshot| snapshot.plugin().get(plugin))
        },
        name,
    )
}

pub(super) fn enforce_plugin_callback_allowlist_from_root(
    process_env: &orbit_common::EnvSnapshot,
    opener: StoreOpener,
    global_root: &Path,
    name: &str,
) -> Result<(), OrbitError> {
    let resolution = resolve_plugin_callback_session(process_env, global_root)?;
    if matches!(resolution, CallbackResolution::None) {
        return Ok(());
    }
    let db = orbit_config::resolved_audit_db_path(
        process_env,
        &orbit_config::ConfigRoots::global_only(global_root),
    )?;
    // Only the plugin's row is read, so nothing here needs, or in a
    // confined plugin backend's child could have, the database to write.
    let store = opener.open_read_only(&db)?;
    apply_callback_resolution(
        resolution,
        global_root,
        |plugin| {
            store
                .read()
                .and_then(|snapshot| snapshot.plugin().get(plugin))
        },
        name,
    )
}

/// Refuse a plain CLI command invoked by a plugin backend [ORB-12876].
///
/// `enforce_plugin_callback_allowlist` gates the two entry points a backend
/// is allowed — `orbit tool run` and MCP `tools/call` — against
/// `permissions.orbit_tools`. Every *other* CLI command reads governed data
/// without ever consulting that allowlist, so a plugin granted nothing but
/// `orbit.task.list` could still run `orbit workspace list --format json` or
/// `orbit run show <id>` and read whatever the CLI exposes.
///
/// The repair is the rule the design already states
/// (`docs/design/plugins/2_design.md` §4.2): a backend reaches Orbit only
/// through a tool call, so the CLI refuses it everything else. Scoring each
/// command against the allowlist instead would need a command-to-tool mapping
/// that does not exist and would leave every unmapped — and every newly
/// added — command open by default, which is the structural hole being
/// closed.
///
/// `invocation` names the refused command for the operator (`workspace
/// list`); it is `None` for a command that declares no audit identity.
///
/// Called from the CLI's single pre-dispatch chokepoint, before generation
/// pinning and runtime bootstrap, so a refused plugin child performs no part
/// of the command it asked for.
pub fn refuse_plugin_child_cli_command(
    process_env: &orbit_common::EnvSnapshot,
    global_root: &Path,
    invocation: Option<&str>,
) -> Result<(), OrbitError> {
    match resolve_plugin_callback_session(process_env, global_root)? {
        CallbackResolution::None => Ok(()),
        CallbackResolution::Identified(identity) => Err(plugin_cli_surface_refused(
            Some(&identity.provenance.name),
            invocation,
        )),
        // A credential fault is refused on its own terms here, exactly as
        // both tool entry points refuse it, so a broken or borrowed session
        // never reads as an ordinary caller on this surface either.
        CallbackResolution::RetiredCredential(identity) => {
            Err(orbit_tools::plugin::retired_callback_credential(
                identity.as_ref().map(|id| id.provenance.name.as_str()),
            ))
        }
        CallbackResolution::UnidentifiedPluginChild => {
            Err(orbit_tools::plugin::unidentified_plugin_child())
        }
    }
}

/// Refuse a plugin callback before the CLI delivers it to another host.
///
/// The caller has resolved `destination` (a selector, explicit host/workspace
/// address or task id) to a remote host using only the local registry.
/// Callback sessions authorize local tools, not a federated SSH session with
/// host credentials. Resolve the host-issued identity even if a descendant
/// cleared its environment; a missing credential must not enable SSH either.
/// Preflight has no runtime audit guard, so retain the refusal in the
/// operational log with plugin attribution as well as returning it to the child.
pub fn refuse_plugin_child_remote_callback(
    process_env: &orbit_common::EnvSnapshot,
    global_root: &Path,
    tool: &str,
    destination: &str,
) -> Result<(), OrbitError> {
    let plugin = match resolve_plugin_callback_session(process_env, global_root)? {
        CallbackResolution::None => return Ok(()),
        CallbackResolution::Identified(identity) => Some(identity.provenance.name),
        CallbackResolution::RetiredCredential(identity) => {
            identity.map(|identity| identity.provenance.name)
        }
        CallbackResolution::UnidentifiedPluginChild => None,
    };
    let message = format!(
        "cross-host callbacks are not supported from confined plugins; destination \
         '{destination}' names another host. Use a workspace on this host"
    );
    let error = OrbitError::PolicyDenied(message);
    tracing::warn!(
        plugin = plugin.as_deref().unwrap_or("unidentified"),
        tool,
        workspace = destination,
        code = "policy_denied",
        "{error}"
    );
    Err(error)
}

fn plugin_cli_surface_refused(plugin: Option<&str>, invocation: Option<&str>) -> OrbitError {
    let who = match plugin {
        Some(plugin) => format!("plugin '{plugin}'"),
        None => "a plugin backend".to_string(),
    };
    let what = match invocation {
        Some(invocation) => format!("run `orbit {invocation}`"),
        None => "run this command".to_string(),
    };
    OrbitError::PolicyDenied(format!(
        "{who} may not {what}; a plugin backend reaches Orbit only through `orbit tool run \
         <tool>` (or its `orbit <ns> <verb>` spelling) and MCP `tools/call` over `orbit mcp \
         serve`, and only for tools in its granted `permissions.orbit_tools` allowlist"
    ))
}

fn apply_callback_resolution(
    resolution: CallbackResolution,
    global_root: &Path,
    get_plugin: impl Fn(&str) -> Result<Option<InstalledPlugin>, OrbitError>,
    name: &str,
) -> Result<(), OrbitError> {
    match resolution {
        CallbackResolution::None => Ok(()),
        CallbackResolution::Identified(identity) => {
            let installed = get_plugin(&identity.provenance.name)?;
            stamp_callback_plugin_provenance(&identity, installed.as_ref());
            refuse_unless_recorded(global_root, installed.as_ref(), &identity, name)
        }
        CallbackResolution::RetiredCredential(identity) => {
            if let Some(identity) = identity.as_ref() {
                let installed = get_plugin(&identity.provenance.name).ok().flatten();
                stamp_callback_plugin_provenance(identity, installed.as_ref());
            }
            Err(orbit_tools::plugin::retired_callback_credential(
                identity.as_ref().map(|id| id.provenance.name.as_str()),
            ))
        }
        // A confined backend descendant with no credential. It is not an
        // ordinary caller: `setsid` sheds ancestry, not the sandbox, and the
        // sandbox is what refused it the host-issued session directory.
        CallbackResolution::UnidentifiedPluginChild => {
            Err(orbit_tools::plugin::unidentified_plugin_child())
        }
    }
}

/// A callback may do only what *both* halves of its authority still allow.
///
/// The recorded install answers "what is this plugin granted now": it is
/// re-read on every call so revoking a grant, disabling the row, or narrowing
/// the manifest takes effect on the live session's very next callback. The
/// host-issued session answers "what was the caller that spawned this child
/// allowed to reach": it is fixed at mint time, so no later edit to the row —
/// by an operator, or by the backend itself, which can write its own install
/// tree — can hand a running child authority its caller never had
/// [ORB-12801].
///
/// Their intersection is therefore monotone downwards for the life of a
/// session: it can only ever narrow.
fn refuse_unless_recorded(
    global_root: &Path,
    installed: Option<&InstalledPlugin>,
    identity: &PluginCallbackIdentity,
    name: &str,
) -> Result<(), OrbitError> {
    let recorded = match installed {
        Some(installed) => recorded_orbit_tools(global_root, installed)?,
        None => Vec::new(),
    };
    // Narrowed per action, the same way the ceiling was minted: a recorded
    // family the session admits only partly keeps just those actions.
    let allowed =
        orbit_types::workflow::narrow_tool_entries(&recorded, |tool| identity.ceiling_admits(tool));
    // An entry is a tool, a whole family or one `family:action`; `name` is
    // the tool or the operation serving a family action.
    if orbit_types::workflow::tool_allowed(name, &allowed) {
        return Ok(());
    }
    let plugin = &identity.provenance.name;
    let mut message = format!(
        "tool '{name}' is not in plugin '{plugin}''s granted orbit_tools allowlist [{}]; the \
         manifest must request it under `permissions.orbit_tools` and the host must grant \
         `orbit_tools`",
        allowed
            .iter()
            .map(|tool| tool.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    );
    // Separate the two refusals for the operator: a tool the plugin was never
    // granted reads differently from one it holds but this caller does not.
    if orbit_types::workflow::tool_allowed(name, &recorded) {
        message.push_str(&format!(
            "; the plugin does request it, but the caller that spawned this backend could reach \
             only [{}], and a live callback session's authority never widens",
            identity.effective_tools.join(", ")
        ));
    }
    Err(OrbitError::PolicyDenied(message))
}

fn stamp_callback_plugin_provenance(
    identity: &PluginCallbackIdentity,
    installed: Option<&InstalledPlugin>,
) {
    let mut provenance = identity.provenance.clone();
    if let Some(installed) = installed {
        provenance.grants = installed.grants.clone();
    }
    CALLBACK_PLUGIN_PROVENANCE.with(|cell| {
        *cell.borrow_mut() = Some(CallbackAttribution {
            plugin: provenance,
            decision: identity.decision.clone(),
        });
    });
}

pub(super) fn take_callback_plugin_provenance() -> Option<CallbackAttribution> {
    CALLBACK_PLUGIN_PROVENANCE.with(|cell| cell.replace(None))
}

fn recorded_orbit_tools(
    global_root: &Path,
    installed: &InstalledPlugin,
) -> Result<Vec<String>, OrbitError> {
    if !installed.enabled
        || !installed
            .grants
            .iter()
            .any(|grant| PluginGrant::parse(grant) == Some(PluginGrant::OrbitTools))
    {
        return Ok(Vec::new());
    }
    // The allowlist is read from the tree the row names, and the row is
    // writable by the very backend this gate confines. The load pass checks
    // the same thing [ORB-12785], but a backend already running can relocate
    // its row without a reload, so the path is checked again here rather than
    // reading an allowlist out of a manifest the backend wrote. The cached
    // load keeps that property: the cache key is the full `InstalledPlugin`
    // row plus the manifest stamp (or digest when the stamp moved), so a
    // relocated row or a rewritten manifest misses the cache and reloads
    // from the tree the current row names.
    verify_install_path(global_root, installed).map_err(OrbitError::PolicyDenied)?;
    let loaded = load_installed_plugin(installed).map_err(|error| {
        OrbitError::PolicyDenied(format!(
            "plugin '{}' callback allowlist cannot be read from the recorded install: {error}",
            installed.name
        ))
    })?;
    Ok(loaded.manifest.spec.permissions.orbit_tools.clone())
}

pub(super) fn read_proc_allowed_programs_from_env(env: &EnvSnapshot) -> Vec<String> {
    env.orbit_proc_allowed_programs()
        .and_then(OsStr::to_str)
        .map(split_env_list)
        .unwrap_or_default()
}

/// Only a complete, explicit deny envelope selects the new program mode.
/// Missing or unknown markers retain the legacy allowlist boundary.
pub(super) fn read_proc_disallowed_programs_from_env(env: &EnvSnapshot) -> Option<Vec<String>> {
    if env.orbit_proc_program_policy().and_then(OsStr::to_str) != Some("deny") {
        return None;
    }
    env.orbit_proc_disallowed_programs()
        .and_then(OsStr::to_str)
        .map(split_env_list)
}

/// The `proc.spawn` budget of the managed activity this process serves: the
/// deadline its CLI runner stamped, under the fixed per-call ceiling.
/// A missing or malformed deadline keeps the unscoped ceiling.
pub(super) fn read_proc_spawn_budget_from_env(env: &EnvSnapshot) -> Option<ProcSpawnBudget> {
    let mut deadline_ms = env
        .orbit_activity_deadline_unix_ms()
        .and_then(OsStr::to_str)?
        .trim()
        .parse::<u64>()
        .ok()?;
    // A fresh call gets the activity's admission credit accumulated so far;
    // the per-call ceiling remains independent and unchanged.
    if let (Some(directory), Some(timeout_ms)) = (
        env.orbit_activity_build_budget_dir()
            .and_then(OsStr::to_str),
        env.orbit_activity_timeout_ms()
            .and_then(OsStr::to_str)
            .and_then(|value| value.parse::<u64>().ok()),
    ) {
        let waits = orbit_common::process::build_budget::read_waits(
            std::path::Path::new(directory),
            timeout_ms,
        );
        deadline_ms = deadline_ms.saturating_add(waits.deadline_extension_ms);
    }
    Some(ProcSpawnBudget {
        deadline: std::time::UNIX_EPOCH + std::time::Duration::from_millis(deadline_ms),
        max_timeout_ms: orbit_tools::PROC_SPAWN_MAX_TIMEOUT_MINUTES * 60_000,
    })
}

pub(super) fn read_activity_tool_policy_from_env(env: &EnvSnapshot) -> ActivityToolPolicyEnv {
    if env.orbit_task_actor_kind().and_then(OsStr::to_str) != Some("agent") {
        return ActivityToolPolicyEnv::default();
    }
    activity_tool_policy_from_env_values(
        env.orbit_activity_tool_policy().and_then(OsStr::to_str),
        env.orbit_activity_tools_deny().and_then(OsStr::to_str),
        env.orbit_activity_name().and_then(OsStr::to_str),
        env.orbit_activity_tools().and_then(OsStr::to_str),
    )
}

/// Resolve a managed agent's tool policy from its envelope values.
///
/// Only an explicit `deny` marker *with* its disallow list selects deny mode.
/// Every other shape — no marker (an allowlist activity, or a run dispatched
/// before deny mode existed), an unknown marker, or a marker whose list did
/// not arrive — keeps the legacy `ORBIT_ACTIVITY_TOOLS` allowlist with its
/// exact historical semantics. A deny-mode dispatcher stamps that allowlist
/// as the concrete callable set, so falling back to it never widens access.
fn activity_tool_policy_from_env_values(
    policy: Option<&str>,
    disallow_list: Option<&str>,
    activity: Option<&str>,
    allowed_tools: Option<&str>,
) -> ActivityToolPolicyEnv {
    let deny_mode = policy.map(str::trim) == Some(ActivityToolPolicyMode::Deny.as_str());
    match disallow_list.filter(|_| deny_mode) {
        Some(raw) => ActivityToolPolicyEnv {
            allowed_tools: Vec::new(),
            deny_policy: Some(ActivityToolDenyPolicy {
                activity: activity
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .unwrap_or("unnamed activity")
                    .to_string(),
                disallow_list: split_env_list(raw),
            }),
        },
        None => ActivityToolPolicyEnv {
            allowed_tools: allowed_tools.map(split_env_list).unwrap_or_default(),
            deny_policy: None,
        },
    }
}

fn split_env_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

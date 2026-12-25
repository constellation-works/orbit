//! What a command may do inside an agent's run, where the run's broker
//! address (`ORBIT_PLUGIN_BROKER`) is set and the run's host owns the stores.
//!
//! A tool call goes to the host through the broker. A plain command that
//! changes state is refused before anything opens, unless the root it would
//! open is an explicit one that shares no directory with the run's roots.

use orbit_cmd::registry_runtime::RegisteredRuntimeFactory;
use orbit_common::{Env, OrbitError, env_vars};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::discover::explicit_root_source;
use super::resolved::Resolved;
use crate::command::operation::BesideRunBroker;

/// How the root a command is aimed at stands to the run's roots.
enum RootStanding {
    /// No explicit root was chosen.
    NotExplicit,
    /// The explicit root and one of the run's roots share a directory.
    Shares {
        source: &'static str,
        root: PathBuf,
        run_root: PathBuf,
    },
    /// The explicit root is proven, by resolved path, to share none.
    Apart,
}

/// Whether this process runs inside an agent's run, beside its broker.
pub(super) fn present(env: &Env) -> bool {
    env.orbit_plugin_broker().is_some()
}

/// Refuse a state-changing plain command beside a run's broker.
pub(super) fn refuse_beside_run_broker(
    beside: &BesideRunBroker,
    command_path: &str,
    resolved: &Resolved,
    root_override: Option<&Path>,
    env: &Env,
) -> Result<(), OrbitError> {
    if !present(env) {
        return Ok(());
    }
    let (tool, reason, overlap) = match beside {
        BesideRunBroker::Reads | BesideRunBroker::Forwards => return Ok(()),
        BesideRunBroker::Refused { tool, reason } => {
            let overlap = match root_standing(resolved, root_override, env)? {
                RootStanding::Apart => return Ok(()),
                RootStanding::NotExplicit => String::new(),
                RootStanding::Shares {
                    source,
                    root,
                    run_root,
                } => format!(
                    " ({source} names {}, which shares a directory with the run's root {})",
                    root.display(),
                    run_root.display()
                ),
            };
            (
                tool.as_deref()
                    .filter(|tool| orbit_core::app::tool::is_active_builtin_tool(tool)),
                *reason,
                overlap,
            )
        }
        BesideRunBroker::RefusedOnHost => (None, None, String::new()),
    };
    let command = if command_path.is_empty() {
        "this command".to_string()
    } else {
        format!("`{command_path}`")
    };
    let reason = reason.map_or(String::new(), |reason| format!(" ({reason})"));
    let remedy = match (beside, tool) {
        (_, Some(tool)) => {
            let call = match orbit_types::tool::tool_family_of_operation(tool) {
                Some((family, action)) => format!(
                    "orbit tool run {} --input '{{\"action\":\"{}\",…}}'",
                    family.name, action.action
                ),
                None => format!("orbit tool run {tool}"),
            };
            format!("call `{call}`, which the run's broker carries to the host")
        }
        (BesideRunBroker::RefusedOnHost, None) => {
            "it changes this host's installation, so the operator runs it outside the run"
                .to_string()
        }
        (_, None) => "no tool call does the same, so the operator runs it outside the run, or \
                      pass `--root` naming an Orbit root apart from the run's"
            .to_string(),
    };
    Err(OrbitError::PolicyDenied(format!(
        "{command} changes state{reason}, and this process runs inside an agent's run, whose \
         host owns the stores: {remedy}{overlap}"
    )))
}

fn root_standing(
    resolved: &Resolved,
    root_override: Option<&Path>,
    env: &Env,
) -> Result<RootStanding, OrbitError> {
    let Some(source) = explicit_root_source(root_override, env) else {
        return Ok(RootStanding::NotExplicit);
    };
    let root = physical(resolved.generation_root()?);
    Ok(match shared_run_root(&root, env)? {
        Some(run_root) => RootStanding::Shares {
            source,
            root,
            run_root,
        },
        None => RootStanding::Apart,
    })
}

/// The environment the rest of this command runs with. Beside a run's
/// broker every store opens write-free and every audit row is reported to
/// the run's host; the one exception is a command aimed at a root proven
/// apart from the run's, which runs as it would outside the run, so it
/// carries on without the broker's address. Anything that cannot be proven
/// apart keeps the address.
pub(super) fn for_command(resolved: &Resolved, root_override: Option<&Path>, env: Env) -> Env {
    if !present(&env)
        || !matches!(
            root_standing(resolved, root_override, &env),
            Ok(RootStanding::Apart)
        )
    {
        return env;
    }
    Env::from_vars(
        env.vars()
            .filter(|(name, _)| *name != OsStr::new(env_vars::ORBIT_PLUGIN_BROKER))
            .map(|(name, value)| (name.to_owned(), value.to_owned())),
    )
}

/// The first of the run's roots that shares a directory with `root`, a
/// resolved path. The run's roots are the host-global root, `~/.orbit`, and
/// the workspace roots this checkout resolves to without an explicit root.
fn shared_run_root(root: &Path, env: &Env) -> Result<Option<PathBuf>, OrbitError> {
    let without_explicit_root = Env::from_vars(
        env.vars()
            .filter(|(name, _)| *name != OsStr::new(env_vars::ORBIT_ROOT)),
    );
    let mut run_roots = vec![
        orbit_core::app::workspace::resolve_global_root(env)?,
        orbit_common::fs::path::global_orbit_dir(env)?,
    ];
    let cwd = std::env::current_dir()?;
    if let Some(roots) =
        RegisteredRuntimeFactory::try_resolve_initialized_roots(&without_explicit_root, &cwd, None)?
    {
        run_roots.push(roots.shared_root);
        run_roots.push(roots.local_root);
    }
    Ok(run_roots
        .iter()
        .map(|run_root| physical(run_root))
        .find(|run_root| root.starts_with(run_root) || run_root.starts_with(root)))
}

fn physical(path: &Path) -> PathBuf {
    orbit_common::fs::physical::physical_with_missing_tail(path)
}

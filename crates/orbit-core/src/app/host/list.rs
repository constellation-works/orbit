//! `orbit host list` and `show`: this machine's row, every registered remote's
//! row (probed live when asked), and one host's detail with its dependents.

use orbit_common::OrbitError;
use orbit_registry::hosts::{
    HostEntry, HostRegistry, ResolvedHost, hosts_path, load_host_registry,
};
use orbit_registry::workspace_registry::{
    WorkspaceRegistryMachineContext, find_workspace_by_id, parse_workspace_registry,
    registry_file_fingerprint, registry_path_for,
};
use orbit_registry::{MachineIdentity, inspect_machine_identity};
use orbit_types::workspace::{WORKSPACE_REGISTRY_SCHEMA_VERSION, WorkspaceCheckoutRole};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use super::dependent::host_dependents;
use super::{
    HostDetail, HostList, HostProbeError, HostRow, HostWorkspace, Ports, in_parallel,
    local_binary_version, local_protocol_fingerprint,
};

// One slot bounds retention even when callers inspect many roots. Only the
// workspace projection is memoized: host facts and remote probe policy remain
// fresh. Read bytes (rather than trusting mtime/length) to observe equal-size
// atomic replacements even on filesystems with coarse timestamp resolution.
static LOCAL_WORKSPACE_PROJECTION: Mutex<Option<LocalWorkspaceProjection>> = Mutex::new(None);

struct LocalWorkspaceProjection {
    path: PathBuf,
    content: String,
    context: WorkspaceRegistryMachineContext,
    workspaces: Result<Vec<HostWorkspace>, HostProbeError>,
}

/// `orbit host list`.
pub fn list_hosts(
    ports: Ports<'_>,
    global_root: &Path,
    probe: bool,
) -> Result<HostList, OrbitError> {
    list_registered_hosts(ports, &load_host_registry(global_root)?, probe)
}

/// [`list_hosts`] over an already loaded host file. The dashboard keeps its
/// last valid load and lists from it while a newer file fails to load.
pub fn list_registered_hosts(
    ports: Ports<'_>,
    registry: &HostRegistry,
    probe: bool,
) -> Result<HostList, OrbitError> {
    let global_root = registry.global_root();
    let local = require_local(registry)?;
    let mut hosts = vec![local_row(global_root, local)];
    let mut remotes = registry.hosts().entries().iter().collect::<Vec<_>>();
    remotes.sort_by_key(|target| target.name.to_ascii_lowercase());
    if probe {
        hosts.extend(in_parallel(&remotes, |target| {
            ports.probe.remote_row(target, &local.id, true)
        }));
    } else {
        hosts.extend(remotes.into_iter().map(entry_row));
    }
    Ok(HostList {
        host_file: hosts_path(global_root),
        legacy: false,
        hosts,
    })
}

/// One host by name or `machine_id`, probed as in [`list_hosts`], with what
/// on this machine depends on it.
pub fn show_host(
    ports: Ports<'_>,
    global_root: &Path,
    selector: &str,
) -> Result<HostDetail, OrbitError> {
    show_registered_host(ports, &load_host_registry(global_root)?, selector)
}

/// [`show_host`] over an already loaded host file.
pub fn show_registered_host(
    ports: Ports<'_>,
    registry: &HostRegistry,
    selector: &str,
) -> Result<HostDetail, OrbitError> {
    let global_root = registry.global_root();
    let local = require_local(registry)?;
    Ok(match registry.resolve(selector)? {
        ResolvedHost::Local(identity) => HostDetail {
            host: local_row(global_root, identity),
            dependents: None,
        },
        ResolvedHost::Entry(entry) => HostDetail {
            host: ports.probe.remote_row(entry, &local.id, true),
            dependents: Some(host_dependents(
                ports.pull_drains,
                global_root,
                &entry.machine_id,
            )?),
        },
    })
}

/// This machine's identity in the host file, or the refusal to run `orbit init`.
pub fn require_local(registry: &HostRegistry) -> Result<&MachineIdentity, OrbitError> {
    registry.local().ok_or_else(|| {
        OrbitError::InvalidInput(
            "this machine has no [machine] identity yet; run `orbit init` first".to_string(),
        )
    })
}

/// A registered remote host's row from its stored fields alone, before any
/// live probe.
pub fn entry_row(target: &HostEntry) -> HostRow {
    HostRow {
        name: target.name.clone(),
        machine_id: target.machine_id.clone(),
        ssh: Some(target.ssh.clone()),
        task_prefix: Some(target.task_prefix.clone()),
        local: false,
        legacy: false,
        reachable: None,
        offline: target
            .offline
            .as_ref()
            .filter(|mark| mark.active_at(chrono::Utc::now()))
            .cloned(),
        error: None,
        binary_version: None,
        source_commit: None,
        build_dirty: None,
        protocol_fingerprint: None,
        host_os: target.host_os.map(|os| os.as_str().to_string()),
        skew: false,
        skew_fields: Vec::new(),
        workspaces: Vec::new(),
    }
}

fn local_row(global_root: &Path, identity: &MachineIdentity) -> HostRow {
    let (workspaces, error) = match local_workspaces(global_root) {
        Ok(workspaces) => (workspaces, None),
        Err(error) => (Vec::new(), Some(error)),
    };
    let build = orbit_common::process::build::current_orbit_build();
    HostRow {
        name: identity.name.clone(),
        machine_id: identity.id.clone(),
        ssh: None,
        task_prefix: Some(identity.task_prefix.clone()),
        local: true,
        legacy: false,
        reachable: Some(true),
        offline: None,
        error,
        binary_version: Some(local_binary_version().to_string()),
        source_commit: build.source_commit,
        build_dirty: Some(build.dirty),
        protocol_fingerprint: Some(local_protocol_fingerprint().to_string()),
        host_os: orbit_types::task::HostOs::current().map(|os| os.as_str().to_string()),
        skew: false,
        skew_fields: Vec::new(),
        workspaces,
    }
}

/// This machine's checkouts, or why its catalog could not be read. A catalog
/// file that does not exist is a readable, empty one; any other failure is not
/// an absence, so callers never see an empty list in its place.
fn local_workspaces(global_root: &Path) -> Result<Vec<HostWorkspace>, HostProbeError> {
    // Serialize sampling and publication too: an older reader must not publish
    // its projection over a newer one and force another parse of that generation.
    let mut cached = LOCAL_WORKSPACE_PROJECTION
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let Ok(global_root) = global_root.canonicalize() else {
        *cached = None;
        return Err(catalog_unreadable("the Orbit root cannot be resolved"));
    };
    let path = registry_path_for(&global_root);
    // The loader's path check rejects registry symlinks and inaccessible roots.
    // Never let a cached value bypass that refusal or an unreadable/missing file.
    if registry_file_fingerprint(&path).is_none() {
        *cached = None;
        return match std::fs::symlink_metadata(&path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            _ => Err(catalog_unreadable("the registry file is not accessible")),
        };
    }
    let content = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(error) => {
            *cached = None;
            return if error.kind() == std::io::ErrorKind::NotFound {
                Ok(Vec::new())
            } else {
                Err(catalog_unreadable("the registry file cannot be read"))
            };
        }
    };
    let Ok(identity) = inspect_machine_identity(&global_root) else {
        *cached = None;
        return Err(catalog_unreadable("this machine's identity cannot be read"));
    };
    let context = WorkspaceRegistryMachineContext::from(&identity);
    if let Some(projection) = cached.as_ref()
        && projection.path == path
        && projection.content == content
        && projection.context == context
    {
        return projection.workspaces.clone();
    }
    tracing::debug!(target: "orbit.hosts.workspace_projection", "workspace_registry_parse");
    let _parse = tracing::debug_span!(target: "orbit.hosts.workspace_projection", "workspace_registry_parse").entered();
    let workspaces = parse_workspace_registry(&content, &context)
        .map(|(registry, _)| project_local_workspaces(&registry))
        .map_err(|_| catalog_unreadable(&rejected_catalog_reason(&content)));
    // A malformed document's failure is memoized with its exact bytes/context,
    // so repairs differ in key and are re-read.
    *cached = Some(LocalWorkspaceProjection {
        path,
        content,
        context,
        workspaces: workspaces.clone(),
    });
    workspaces
}

/// Why the parser rejected `content`, worded without echoing any of its bytes.
/// The parser's own messages can quote file content, so the recognized
/// failures are re-derived from the document instead: bytes that are not JSON
/// are malformed, a schema version above this build's limit needs a newer
/// Orbit, and any other rejection is a document that fails validation.
fn rejected_catalog_reason(content: &str) -> String {
    #[derive(serde::Deserialize)]
    struct SchemaProbe {
        schema_version: Option<u64>,
    }
    // Check the whole document's JSON syntax before the typed probe: the probe
    // stops at the first field type error, so a truncation after it is unseen.
    if serde_json::from_str::<serde::de::IgnoredAny>(content).is_err_and(|error| !error.is_data()) {
        return "the registry file is malformed".to_string();
    }
    match serde_json::from_str::<SchemaProbe>(content) {
        Ok(SchemaProbe {
            schema_version: Some(version),
        }) if version > u64::from(WORKSPACE_REGISTRY_SCHEMA_VERSION) => format!(
            "the registry file uses schema version {version}, newer than the {WORKSPACE_REGISTRY_SCHEMA_VERSION} this Orbit build supports. Upgrade Orbit on this host; the file is left unchanged"
        ),
        _ => "the registry file is not a valid workspace catalog".to_string(),
    }
}

fn catalog_unreadable(reason: &str) -> HostProbeError {
    HostProbeError {
        code: "workspace_catalog_unreadable".to_string(),
        message: format!("This host's workspace list could not be read: {reason}."),
    }
}

fn project_local_workspaces(
    registry: &orbit_types::workspace::WorkspaceRegistry,
) -> Vec<HostWorkspace> {
    registry
        .checkouts
        .iter()
        .filter_map(|checkout| {
            let workspace = find_workspace_by_id(registry, &checkout.workspace_id)?;
            let replica = checkout.role == Some(WorkspaceCheckoutRole::Replica);
            Some(HostWorkspace {
                id: workspace.id.clone(),
                name: workspace.name.clone(),
                role: if replica { "replica" } else { "owner" },
                owner_machine_id: if replica {
                    checkout.owner_machine_id.clone()
                } else {
                    workspace.owner_machine_id.clone()
                },
                status: workspace.status.to_string(),
                base_branch: workspace.base_branch.clone(),
                ship_mode: orbit_types::workflow::resolved_ship_mode(workspace)
                    .as_input_value()
                    .to_string(),
            })
        })
        .collect()
}

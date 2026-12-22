use orbit_common::Env;
#[cfg(target_os = "macos")]
use orbit_common::fs::physical::canonicalize_existing_prefix;
use orbit_engine::{DispatchError, ResolvedSandbox};
use orbit_types::policy::{ResolvedFsProfile, UNRESTRICTED_FS_PROFILE, WorkspaceWriteScope};
use orbit_types::workflow::ExecutorSandboxKind;
use std::path::Path;
use std::path::PathBuf;

#[cfg(target_os = "linux")]
use super::provider_state::append_linux_provider_state_roots;
#[cfg(target_os = "linux")]
use super::runtime_grants::{
    append_linux_codex_side_write_roots, append_linux_runtime_write_roots,
};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::worktree::{active_worktree_root, recovery_checkout_root};
use crate::adapter::engine_host::runtime_host::agent::agent_provider_config;
use crate::runtime::Base;
use crate::runtime::Stored;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::runtime::git_sandbox::append_git_denies;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::runtime::plugin::sandbox_mask::prepare_agent_mask;
use crate::runtime::recovery_authority::append_recovery_authority_denies;

pub(crate) fn resolve_executor_sandbox(
    runtime: &Stored,
    env: &Env,
    provider: &str,
    fs_profile: Option<&str>,
    subprocess_cwd: Option<&Path>,
) -> Result<Option<ResolvedSandbox>, DispatchError> {
    resolve_executor_sandbox_on_with_env(
        runtime,
        env,
        provider,
        fs_profile,
        subprocess_cwd,
        std::env::consts::OS,
    )
}

/// [`resolve_executor_sandbox`] with the host OS injected, so the refusal of a
/// sandbox kind the OS has no backend for can be exercised on any CI host.
#[cfg(test)]
pub(super) fn resolve_executor_sandbox_on(
    runtime: &Stored,
    provider: &str,
    fs_profile: Option<&str>,
    subprocess_cwd: Option<&Path>,
    host_os: &str,
) -> Result<Option<ResolvedSandbox>, DispatchError> {
    resolve_executor_sandbox_on_with_env(
        runtime,
        runtime.base().env(),
        provider,
        fs_profile,
        subprocess_cwd,
        host_os,
    )
}

fn resolve_executor_sandbox_on_with_env(
    runtime: &Stored,
    env: &Env,
    provider: &str,
    fs_profile: Option<&str>,
    subprocess_cwd: Option<&Path>,
    host_os: &str,
) -> Result<Option<ResolvedSandbox>, DispatchError> {
    // Only the Linux sandbox reads provider state roots from the environment.
    #[cfg(not(target_os = "linux"))]
    let _ = env;
    let executor = runtime.get_executor_def(provider).map_err(|err| {
        DispatchError::CliInvocationFailed(format!(
            "load executor `{provider}` for sandbox resolution: {err}"
        ))
    })?;
    let Some(executor) = executor else {
        return Ok(None);
    };
    let Some(kind) = executor.sandbox else {
        return Ok(None);
    };
    // A declared sandbox is a host precondition, never a runtime fallback:
    // refuse before any provider argv is built or child spawned.
    if !kind.is_available_on(host_os) {
        return Err(DispatchError::CliInvocationPermanent(
            sandbox_unavailable_message(provider, kind, host_os),
        ));
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let recovery_checkout =
        subprocess_cwd.and_then(|cwd| recovery_checkout_root(runtime.base(), cwd));
    match kind {
        // Carry explicit off through preparation so the runner can suppress
        // provider-inner sandboxing and audit the choice without probing an OS
        // wrapper or resolving filesystem grants that will not be enforced.
        ExecutorSandboxKind::Off => Ok(Some(ResolvedSandbox {
            kind,
            fs_profile: ResolvedFsProfile {
                name: UNRESTRICTED_FS_PROFILE.to_string(),
                read: Vec::new(),
                modify: Vec::new(),
            },
            workspace_write_scope: None,
            allow_fallback: false,
            managed_worktree: false,
            runtime_write_authority: Vec::new(),
            mask: None,
        })),
        ExecutorSandboxKind::MacosSandboxExec => {
            #[cfg(not(target_os = "macos"))]
            {
                Err(DispatchError::CliInvocationPermanent(
                    sandbox_unavailable_message(provider, kind, std::env::consts::OS),
                ))
            }
            #[cfg(target_os = "macos")]
            {
                // Read-only reviewer activities may run from an invocation-owned
                // inspection checkout, so their read grants must follow that
                // checkout. Recovery also needs its own checkout-relative
                // grants and denies. Other profiles stay anchored at the
                // registered workspace.
                //
                // A run also reads the registered checkout, so its read denies
                // apply under every profile. A run working elsewhere gets them
                // for its own place too: the directory it starts in for reviewer
                // and recovery runs and for one started outside the checkout,
                // or the managed worktree holding that directory.
                let profile_root = if fs_profile == Some("reviewer") || recovery_checkout.is_some()
                {
                    subprocess_cwd
                } else {
                    None
                };
                let resolve_profile = |root: Option<&Path>| {
                    resolve_fs_profile_absolute(runtime.base(), fs_profile, root).map_err(|err| {
                        DispatchError::CliInvocationFailed(format!(
                            "resolve fsProfile for sandbox: {err}"
                        ))
                    })
                };
                let (mut resolved, mut workspace_write_scope) = resolve_profile(profile_root)?;
                if let Some(own) = profile_root
                    && canonicalize_existing_prefix(own)
                        != canonicalize_existing_prefix(&runtime.base().paths().repo_root)
                {
                    append_read_denies(&mut resolved, resolve_profile(None)?.0.read);
                }
                // A writer from the active managed worktree takes its `modify`
                // rules from that worktree, as on Linux: the profile's grants
                // and every policy deny, `**/.env` included, then apply inside
                // the worktree rather than the registered checkout. Re-allowing
                // the bare worktree after the policy denies would instead
                // override them all under SBPL last-match-wins.
                if profile_root.is_none()
                    && let Some(worktree) =
                        subprocess_cwd.and_then(|cwd| active_worktree_root(runtime.base(), cwd))
                {
                    let (worktree_profile, worktree_scope) = resolve_profile(Some(&worktree))?;
                    append_read_denies(&mut resolved, worktree_profile.read);
                    resolved.modify = worktree_profile.modify;
                    workspace_write_scope = worktree_scope;
                } else if profile_root.is_none()
                    && let Some(own) = subprocess_cwd
                    && !canonicalize_existing_prefix(own).starts_with(canonicalize_existing_prefix(
                        &runtime.base().paths().repo_root,
                    ))
                {
                    append_read_denies(&mut resolved, resolve_profile(Some(own))?.0.read);
                }
                // Same boundary as linux-bwrap: an activity profile with an
                // empty modify surface stays a non-writer of the source tree
                // and the primary workspace. Every positive entry below compiles
                // to an SBPL write allow, so Codex side roots and workspace
                // `.orbit` stores are gated on the profile itself. Provider
                // state directories come from the SBPL compiler and global
                // Orbit runtime stores stay available.
                let grants_workspace_modify =
                    resolved.modify.iter().any(|rule| !rule.starts_with('!'));
                if grants_workspace_modify {
                    append_codex_side_write_roots(runtime.base(), provider, &mut resolved)?;
                }
                append_orbit_child_runtime_write_roots(
                    runtime.base(),
                    grants_workspace_modify,
                    &mut resolved,
                );
                // A profile anchored at the registered checkout names its live
                // host-clock stores in the policy carve-outs. Deny them after
                // the Codex side roots and runtime grants from every cwd; a
                // worktree anchor keeps the carve-outs on its own `.orbit`.
                deny_registered_checkout_host_stores(runtime.base(), &mut resolved);
                append_terminal_denies(
                    runtime.base(),
                    subprocess_cwd,
                    recovery_checkout.as_deref(),
                    &mut resolved,
                )?;
                Ok(Some(ResolvedSandbox {
                    kind,
                    fs_profile: resolved,
                    workspace_write_scope: Some(workspace_write_scope),
                    allow_fallback: executor.allow_fallback,
                    managed_worktree: recovery_checkout.is_some(),
                    runtime_write_authority: Vec::new(),
                    mask: Some(agent_sandbox_mask(runtime.base())?),
                }))
            }
        }
        ExecutorSandboxKind::LinuxBwrap => {
            #[cfg(not(target_os = "linux"))]
            {
                Err(DispatchError::CliInvocationPermanent(
                    sandbox_unavailable_message(provider, kind, std::env::consts::OS),
                ))
            }
            #[cfg(target_os = "linux")]
            {
                let (mut resolved, workspace_write_scope) =
                    resolve_fs_profile_absolute(runtime.base(), fs_profile, subprocess_cwd)
                        .map_err(|err| {
                            DispatchError::CliInvocationFailed(format!(
                                "resolve fsProfile for linux-bwrap: {err}"
                            ))
                        })?;
                // Runtime and provider conveniences must not turn an activity
                // profile with an empty modify surface into a workspace writer.
                // Besides violating that profile, workspace re-allows make a
                // direct Bubblewrap invocation unable to enforce global
                // non-subtree denies such as `**/.env` for paths created after
                // spawn. Provider state and global Orbit runtime roots remain
                // available below; neither overlaps workspace-relative denies.
                let grants_workspace_modify =
                    resolved.modify.iter().any(|rule| !rule.starts_with('!'));
                let mut runtime_write_authority = Vec::new();
                if grants_workspace_modify {
                    append_linux_codex_side_write_roots(
                        runtime.base(),
                        provider,
                        &mut resolved,
                        &mut runtime_write_authority,
                    )?;
                }
                append_linux_runtime_write_roots(
                    runtime.base(),
                    subprocess_cwd,
                    grants_workspace_modify,
                    &mut resolved,
                    &mut runtime_write_authority,
                )?;
                append_linux_provider_state_roots(env, provider, &mut resolved)?;
                // A worktree cwd absolutizes the versioned exceptions under
                // that worktree. The registered checkout does not: the same
                // carve-outs would grant its live host-clock stores. No grant
                // above reaches those stores from a worktree cwd: Codex side
                // roots and runtime grants are path-shaped stores only.
                if anchored_at_registered_checkout(runtime.base(), subprocess_cwd) {
                    deny_registered_checkout_host_stores(runtime.base(), &mut resolved);
                }
                append_terminal_denies(
                    runtime.base(),
                    subprocess_cwd,
                    recovery_checkout.as_deref(),
                    &mut resolved,
                )?;
                // Recovery is host-prepared too. Its policy includes future
                // filename denies that need the same post-run guard as a task
                // worktree, even after the .orbit mount anchor exists.
                let managed_worktree = recovery_checkout.is_some()
                    || subprocess_cwd
                        .and_then(|cwd| active_worktree_root(runtime.base(), cwd))
                        .is_some();
                Ok(Some(ResolvedSandbox {
                    kind,
                    fs_profile: resolved,
                    workspace_write_scope: Some(workspace_write_scope),
                    allow_fallback: executor.allow_fallback,
                    managed_worktree,
                    runtime_write_authority,
                    mask: Some(agent_sandbox_mask(runtime.base())?),
                }))
            }
        }
    }
}

/// Add the read denies among `rules`, resolved against another directory, to
/// `resolved`.
#[cfg(target_os = "macos")]
fn append_read_denies(resolved: &mut ResolvedFsProfile, rules: Vec<String>) {
    resolved
        .read
        .extend(rules.into_iter().filter(|rule| rule.starts_with('!')));
}

/// Append recovery and Git denies after every OS-specific convenience grant.
/// Preserve their order and first-error behavior on both supported platforms.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn append_terminal_denies(
    runtime: &Base,
    subprocess_cwd: Option<&Path>,
    recovery_checkout: Option<&Path>,
    resolved: &mut ResolvedFsProfile,
) -> Result<(), DispatchError> {
    append_recovery_authority_deny(runtime, resolved)?;
    // Host Git state is never a provider convenience grant. Append
    // these last so even a side root inside metadata stays denied.
    append_git_denies(&runtime.paths().repo_root, resolved)
        .map_err(git_protection_dispatch_error)?;
    if let Some(cwd) = subprocess_cwd {
        append_git_denies(cwd, resolved).map_err(git_protection_dispatch_error)?;
    }
    deny_recovery_checkout_orbit(recovery_checkout, resolved);
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn git_protection_dispatch_error(error: orbit_common::OrbitError) -> DispatchError {
    match error {
        orbit_common::OrbitError::GitObjectLinkEscape(message) => {
            DispatchError::GitObjectLinkEscape(message)
        }
        other => DispatchError::CliInvocationPermanent(other.to_string()),
    }
}

/// Recovery has no writable Orbit stores. Preserve only its existing scratch
/// exception, with subsequent deny rules, after all convenience grants.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn deny_recovery_checkout_orbit(checkout: Option<&Path>, resolved: &mut ResolvedFsProfile) {
    if let Some(checkout) = checkout {
        let scratch = format!("{}/.orbit/tmp/**", checkout.display());
        let scratch_rules = resolved
            .modify
            .iter()
            .position(|rule| rule == &scratch)
            .map(|index| {
                resolved.modify[index..]
                    .iter()
                    .filter(|rule| *rule == &scratch || rule.starts_with('!'))
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        resolved
            .modify
            .push(format!("!{}/.orbit/**", checkout.display()));
        resolved.modify.extend(scratch_rules);
    }
}

/// Refusal for an executor whose declared sandbox has no backend on `host_os`.
///
/// Names both remedies: the platform's native backend where one exists, and
/// otherwise WSL2 (the supported Windows runtime). The explicit, audited
/// `spec.sandbox: off` opt-out applies everywhere.
fn sandbox_unavailable_message(provider: &str, kind: ExecutorSandboxKind, host_os: &str) -> String {
    let native = [
        ExecutorSandboxKind::MacosSandboxExec,
        ExecutorSandboxKind::LinuxBwrap,
    ]
    .into_iter()
    .find(|candidate| candidate.target_os() == Some(host_os));
    let remedy = match native {
        Some(native) => format!(
            "set `spec.sandbox: {native}` on the executor, or `spec.sandbox: off` to run it explicitly without an OS sandbox"
        ),
        None => format!(
            "Orbit has no sandbox backend for `{host_os}`; on Windows run Orbit inside WSL2, or set `spec.sandbox: off` on the executor to run it explicitly without an OS sandbox"
        ),
    };
    format!(
        "executor `{provider}` declares sandbox `{kind}` but current platform is `{host_os}`; {remedy}"
    )
}

/// Hide plugin state and the plugin secret store (design
/// `docs/design/plugins/specs/agent-call-broker.md` §6) and the clock credentials
/// file from the sandboxed process. Also hide authenticated SSH control
/// sockets under the invoking user's home, independent of the runtime root.
///
/// Every sandboxed launch gets the mask, whether or not its run's broker then
/// binds: a broker that fails costs the run its plugin calls, never the mask.
/// A host that cannot lay the mask refuses the launch rather than start the
/// agent with the trees readable.
///
/// `clock.env` holds every credential the clock hands out; the tick passes a
/// workspace only the names its `execution.env.pass` admits, so an agent must
/// not read the file itself. It is resolved under the configured global root,
/// which need not be `~/.orbit`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn agent_sandbox_mask(
    runtime: &Base,
) -> Result<orbit_engine::SandboxMask, DispatchError> {
    let global_root = runtime.global_root();
    let prepared = prepare_agent_mask(runtime.env(), &global_root)
        .map_err(|error| DispatchError::CliInvocationPermanent(error.to_string()))?;
    let global_root = global_root.canonicalize().map_err(|error| {
        DispatchError::CliInvocationPermanent(format!(
            "resolve the global root `{}` for the agent sandbox mask: {error}",
            global_root.display()
        ))
    })?;
    Ok(orbit_engine::SandboxMask {
        sentinel: prepared.sentinel,
        targets: prepared.trees,
        files: vec![orbit_common::security::operator_env::clock_env_file_path(
            &global_root,
        )],
    })
}

/// Resolve the activity's fsProfile against the active policy, then expand
/// every workspace-relative `read` / `modify` rule to an absolute path under
/// the workspace root. The kernel's `subpath` predicate is meaningless for
/// relative paths, so this is the layer that turns Orbit's policy into a
/// payload `sandbox-exec` can enforce.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn resolve_fs_profile_absolute(
    runtime: &Base,
    fs_profile: Option<&str>,
    workspace_override: Option<&Path>,
) -> Result<(ResolvedFsProfile, WorkspaceWriteScope), orbit_common::OrbitError> {
    let profile_name = fs_profile.unwrap_or(UNRESTRICTED_FS_PROFILE);
    let resolved = runtime
        .policy_engine()
        .def()
        .effective_profile(profile_name)?;
    let given = workspace_override.unwrap_or(&runtime.paths().repo_root);
    let workspace_root = given.canonicalize().unwrap_or_else(|_| given.to_path_buf());
    // Rules are text, so a root that text cannot name exactly gets none.
    let (Some(_), Some(workspace_str)) = (given.to_str(), workspace_root.to_str()) else {
        return Err(orbit_common::OrbitError::PolicyDenied(format!(
            "workspace root `{}` is not valid UTF-8, so no filesystem rule can name it",
            given.display()
        )));
    };
    let workspace_str = workspace_str.to_string();

    let profile = ResolvedFsProfile {
        name: resolved.name,
        read: resolved
            .read
            .into_iter()
            .map(|rule| absolutize_rule(&workspace_str, &rule))
            .collect(),
        modify: resolved
            .modify
            .into_iter()
            .map(|rule| absolutize_rule(&workspace_str, &rule))
            .collect(),
    };
    let workspace_scope = WorkspaceWriteScope::new(workspace_root, &profile);
    Ok((profile, workspace_scope))
}

/// Codex's `--add-dir` side roots from the runtime provider config, as
/// absolute paths. Each OS grants them only as runtime stores, through
/// [`side_root_store`].
pub(super) fn codex_side_write_roots(
    runtime: &Base,
    provider: &str,
) -> Result<Vec<PathBuf>, DispatchError> {
    // Codex is the only `backend: cli` provider that ships its own writable
    // root surface (`--add-dir` fed from `writable_dirs_json`). Claude and
    // Gemini have no analogous CLI flag — their startup-time writes are
    // confined to their state directories, which `compile_macos_sandbox_profile`
    // already grants via the per-provider state-dir allowances. If a future
    // provider gains a side-root surface, add a sibling appender. See
    // T20260428-14.
    if provider != "codex" {
        return Ok(Vec::new());
    }

    let config = agent_provider_config(runtime);
    let Some(raw_dirs) = config.get("writable_dirs_json") else {
        return Ok(Vec::new());
    };
    let writable_dirs: Vec<String> = serde_json::from_str(raw_dirs).map_err(|err| {
        DispatchError::CliInvocationFailed(format!(
            "parse codex writable_dirs_json for sandbox: {err}"
        ))
    })?;

    let workspace_root = runtime
        .paths()
        .repo_root
        .canonicalize()
        .unwrap_or_else(|_| runtime.paths().repo_root.clone());
    let workspace_str = workspace_root.display().to_string();
    Ok(writable_dirs
        .iter()
        .filter_map(|dir| absolutize_side_write_root(&workspace_str, dir))
        .map(PathBuf::from)
        .collect())
}

/// The runtime root holding side root `dir` as one of its stores, and the
/// store's path below that root.
///
/// A bare directory rule grants its whole subtree under both the Bubblewrap
/// mount compiler and the SBPL `subpath` compiler, so a runtime root itself,
/// or anything outside the runtime roots, is never a store: granting it would
/// open host config, the `orbit` binary, the host clock's stores and other
/// runs' worktrees. [ORB-14538]
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn side_root_store<'a>(roots: &[&'a Path], dir: &Path) -> Option<(&'a Path, String)> {
    let store = roots
        .iter()
        .filter_map(|root| {
            let relative = dir.strip_prefix(root).ok()?;
            let named = relative.components().next().is_some()
                && relative
                    .components()
                    .all(|part| matches!(part, std::path::Component::Normal(_)));
            named.then_some((*root, relative.to_str()?.to_string()))
        })
        .max_by_key(|(root, _)| root.as_os_str().len());
    if store.is_none() {
        tracing::warn!(
            side_root = %dir.display(),
            "skipping a Codex side-write root that is not an Orbit runtime store"
        );
    }
    store
}

/// macOS grant for Codex's side roots: each one as a contained runtime store.
#[cfg(any(target_os = "macos", all(target_os = "linux", test)))]
pub(super) fn append_codex_side_write_roots(
    runtime: &Base,
    provider: &str,
    resolved: &mut ResolvedFsProfile,
) -> Result<(), DispatchError> {
    let global_root = canonical_or_lexical(&runtime.paths().global_dir);
    let workspace_orbit = canonical_or_lexical(&runtime.paths().orbit_dir);
    for dir in codex_side_write_roots(runtime, provider)? {
        let Some((root, relative)) = side_root_store(&[&global_root, &workspace_orbit], &dir)
        else {
            continue;
        };
        let Some(store) = contained_runtime_store(root, &relative) else {
            continue;
        };
        // Append even when the root already appears earlier: SBPL is
        // last-match-wins, and these host-owned roots must land after
        // policy-derived denies such as `.orbit/**`.
        resolved.modify.push(format!("{}/**", store.display()));
    }
    Ok(())
}

/// Allow the nested Orbit processes launched by provider CLIs to initialize
/// only the runtime stores they need while staying inside the outer sandbox.
///
/// Gemini, Antigravity, and Claude do not have a codex-style `--add-dir` side
/// channel, but their MCP/tool calls still execute `orbit ...` as a
/// sandbox-inherited child.
/// Those child processes initialize global logs/audit/databases/tasks plus the
/// workspace stores exposed by activity tool allowlists.
///
/// Inventory boundary: this list follows currently activity-exposed Orbit write
/// tools. Registered-but-not-exposed stores such as ADRs and graph write roots
/// stay denied until the corresponding tools are added to those activity
/// allowlists. Keep the grants path-shaped instead of re-allowing the whole
/// home directory or workspace `.orbit` tree.
///
/// Global runtime stores are granted when they resolve inside the global root.
/// The host cache and workspace stores also require `grants_workspace_modify`,
/// so a read-only activity profile never becomes a primary-workspace writer.
/// The one exception is the workspace lexical index (`state/semantic.db*`):
/// it rides with the global task store, because a read-only profile lane that
/// writes tasks through nested Orbit tools (the resident cycle) indexes each
/// task it saves, and the grant names only the database and its sidecars,
/// never `state/**` [ORB-24077]. Every store must stay inside its runtime root
/// after symlink resolution.
#[cfg(any(target_os = "macos", all(target_os = "linux", test)))]
pub(super) fn append_orbit_child_runtime_write_roots(
    runtime: &Base,
    grants_workspace_modify: bool,
    resolved: &mut ResolvedFsProfile,
) {
    let global_root = runtime
        .paths()
        .global_dir
        .canonicalize()
        .unwrap_or_else(|_| runtime.paths().global_dir.clone());
    let workspace_orbit = runtime
        .paths()
        .orbit_dir
        .canonicalize()
        .unwrap_or_else(|_| runtime.paths().orbit_dir.clone());
    for (relative, suffix) in [
        ("state/logs", "/**"),
        ("state/audit", "/**"),
        ("orbit.db", "*"),
        ("tasks", "/**"),
    ] {
        append_contained_runtime_modify_root(&global_root, relative, suffix, resolved);
    }
    append_contained_runtime_modify_root(&workspace_orbit, "state/semantic.db", "*", resolved);

    if !grants_workspace_modify {
        return;
    }

    // Language-neutral host cache seam shared across worktrees. Not an
    // activity-tool store and not a shared Cargo target directory.
    // Implementer-only, as on Linux. [ORB-11259]
    append_contained_runtime_modify_root(&global_root, "cache", "/**", resolved);
    for (relative, suffix) in [
        ("tasks", "/**"),
        ("frictions", "/**"),
        ("state/audit", "/**"),
        ("state/logs", "/**"),
    ] {
        append_contained_runtime_modify_root(&workspace_orbit, relative, suffix, resolved);
    }
}

/// Match the SBPL compiler's physical path identity before granting a store,
/// including missing descendants of existing symlinked ancestors. Drop an
/// unresolved link as well: it could acquire an outside target before the
/// compiler resolves the rule. Safe stores need not exist yet.
#[cfg(any(target_os = "macos", all(target_os = "linux", test)))]
fn append_contained_runtime_modify_root(
    root: &Path,
    relative: &str,
    suffix: &str,
    resolved: &mut ResolvedFsProfile,
) {
    if let Some(physical) = contained_runtime_store(root, relative) {
        append_unique_modify_root(resolved, format!("{}{suffix}", physical.display()));
    }
}

/// The physical path of runtime store `relative`, or `None` when its
/// containment in `root` cannot be established.
#[cfg(any(target_os = "macos", all(target_os = "linux", test)))]
fn contained_runtime_store(root: &Path, relative: &str) -> Option<PathBuf> {
    let physical = orbit_common::fs::physical::physical_with_missing_tail(&root.join(relative));
    let mut ancestor = physical.as_path();
    let contained = physical.starts_with(root)
        && loop {
            match std::fs::symlink_metadata(ancestor) {
                Ok(metadata) => break !metadata.is_symlink(),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let Some(parent) = ancestor.parent() else {
                        break false;
                    };
                    ancestor = parent;
                }
                Err(_) => break false,
            }
        };
    if !contained {
        tracing::warn!(
            runtime_root = %root.display(),
            store = relative,
            "skipping sandbox grant for a runtime store whose physical containment cannot be established"
        );
        return None;
    }
    Some(physical)
}

/// Registered-checkout stores the host clock and operator config own.
///
/// The default policy re-allows these under whichever directory the profile is
/// anchored to. On Linux, a managed-worktree anchor makes those exceptions
/// refer to that worktree's `.orbit`; a registered-checkout anchor would grant
/// the live auto-task definitions, routines, crew and sandbox config, and
/// resources. Drop those grants and append a terminal deny so later
/// convenience roots cannot reopen the registered stores. macOS appends the
/// denies from every cwd: a writer from a managed worktree takes its `modify`
/// rules from that worktree, so its own `.orbit` exceptions stay writable.
/// `.orbit/tmp/**` stays the worker scratch exception.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn deny_registered_checkout_host_stores(
    runtime: &Base,
    resolved: &mut ResolvedFsProfile,
) {
    let workspace_orbit = runtime
        .paths()
        .orbit_dir
        .canonicalize()
        .unwrap_or_else(|_| runtime.paths().orbit_dir.clone());
    // `(relative, subtree)`: directories are denied as `<path>/**`, the config
    // file as that exact path.
    let stores = [
        ("auto_tasks", true),
        ("routines", true),
        ("config.toml", false),
        ("resources", true),
    ];
    let anchored: Vec<(String, bool)> = stores
        .into_iter()
        .map(|(relative, subtree)| {
            (
                format!("{}/{}", workspace_orbit.display(), relative),
                subtree,
            )
        })
        .collect();

    resolved.modify.retain(|rule| {
        if rule.starts_with('!') {
            return true;
        }
        !anchored
            .iter()
            .any(|(store, _)| rule_names_registered_store(rule, store))
    });
    for (store, subtree) in &anchored {
        let deny = if *subtree {
            format!("!{store}/**")
        } else {
            format!("!{store}")
        };
        resolved.modify.push(deny);
    }
}

/// True when `rule` is a positive grant of `store` or of a path inside it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rule_names_registered_store(rule: &str, store: &str) -> bool {
    let body = rule.strip_suffix("/**").unwrap_or(rule);
    body == store || rule.starts_with(&format!("{store}/"))
}

/// The activity profile is absolutized against the registered checkout.
///
/// A missing cwd uses that checkout. A managed worktree, an inspection
/// checkout, or any other directory does not, so their versioned `.orbit`
/// exceptions stay local to that directory.
#[cfg(target_os = "linux")]
fn anchored_at_registered_checkout(runtime: &Base, subprocess_cwd: Option<&Path>) -> bool {
    let repo = canonical_or_lexical(&runtime.paths().repo_root);
    match subprocess_cwd {
        None => true,
        Some(cwd) => canonical_or_lexical(cwd) == repo,
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn canonical_or_lexical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Deny the host-only recovery authority store, after every convenience grant.
///
/// No grant above names this root, so the rule is a tripwire that keeps a
/// future broadening of the `<global>` grants from reopening it. Both sandbox
/// kinds get it: the boundary is a property of the store, not of one OS.
fn append_recovery_authority_deny(
    runtime: &Base,
    resolved: &mut ResolvedFsProfile,
) -> Result<(), DispatchError> {
    append_recovery_authority_denies(&runtime.paths().global_dir, resolved)
        .map_err(|error| DispatchError::CliInvocationPermanent(error.to_string()))
}

pub(super) fn append_unique_modify_root(resolved: &mut ResolvedFsProfile, root: String) {
    if !resolved.modify.iter().any(|entry| entry == &root) {
        resolved.modify.push(root);
    }
}

fn absolutize_side_write_root(workspace_root: &str, path: &str) -> Option<String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let absolute = if PathBuf::from(trimmed).is_absolute() {
        PathBuf::from(trimmed)
    } else {
        let trimmed = trimmed.trim_start_matches("./");
        if trimmed.is_empty() || trimmed == "." {
            PathBuf::from(workspace_root)
        } else {
            PathBuf::from(workspace_root).join(trimmed)
        }
    };
    let normalized = absolute.canonicalize().unwrap_or(absolute);
    Some(normalized.display().to_string())
}

fn absolutize_rule(workspace_root: &str, rule: &str) -> String {
    let (negated, body) = rule
        .strip_prefix('!')
        .map(|rest| (true, rest))
        .unwrap_or((false, rule));
    let trimmed = body.trim_start_matches("./");
    let absolute = if PathBuf::from(trimmed).is_absolute() {
        trimmed.to_string()
    } else if trimmed.is_empty() || trimmed == "." {
        workspace_root.to_string()
    } else {
        format!("{}/{}", workspace_root.trim_end_matches('/'), trimmed)
    };
    if negated {
        format!("!{absolute}")
    } else {
        absolute
    }
}

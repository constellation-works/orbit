use orbit_common::OrbitError;
use orbit_types::policy::{ResolvedFsProfile, WorkspaceWriteScope};
use std::collections::BTreeSet;
#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::Arc;

use super::credentials::{append_credential_masks, host_credential_denies};
use super::git::append_git_metadata_mounts;
use super::mask::{MountEntry, append_mask_mounts, read_host_mountinfo};
use super::mounts::{
    append_cargo_download_cache_mounts, append_stable_toolchain_mounts, cargo_home_dir,
    cwd_is_writable_root, profile_grants_write, push_mount,
};
use super::probe::bwrap_program_for_audit;
use super::rules::{
    canonical_existing, exact_or_subtree_root, expand_each_rule, is_exact_or_subtree,
    is_narrow_reallow, mount_paths_for_rule, overlaps_writable_root, positive_mount_roots,
    validate_workspace_write_prefixes,
};
use super::spawn::prepare_mount_source;
use super::types::{
    LINUX_STABLE_BUILD_MOUNT, LinuxBwrapCommand, LinuxBwrapMask, LinuxBwrapMountAuthority,
    LinuxBwrapMountEvidence, LinuxBwrapPlan, LinuxBwrapPostRunGuard,
};
use super::write_grants::{CompiledModifyRules, UnsatisfiedWriteGrant};
use crate::credential_paths::CredentialReadDeny;

/// Compile a deterministic Bubblewrap argv. Broad writable roots are emitted
/// before every deny mount. A positive exact/subtree rule that is strictly
/// nested under an earlier deny is emitted in rule order as an explicit narrow
/// re-allow; positive ancestors and equal roots cannot override a deny.
///
/// A narrow re-allow whose anchor is absent cannot be mounted. It is reported
/// on [`LinuxBwrapPlan::dropped_grants`] rather than dropped, so the caller can
/// attribute the resulting denial to a path and a rule instead of leaving the
/// sandboxed process to interpret an EROFS.
///
/// A write-capable profile also binds Cargo's shared download caches writable
/// before any policy mount — see `append_cargo_download_cache_mounts` for why
/// the read-only host mounts cannot stand for them.
///
/// Every plan also hides the host account's well-known credential locations
/// (`~/.ssh`, `~/.aws`, `~/.config/gh`, cargo publish tokens) and per-user
/// runtime sockets (`/run/user/<uid>` and absolute `XDG_RUNTIME_DIR`) behind an empty
/// stand-in, after every other mount — see `super::credentials`.
///
/// The profile's globs are compiled once and every non-subtree rule is
/// expanded up front from one walk per search root; the mount loops and the
/// post-run guard read that expansion rather than walking again.
pub fn compile_linux_bwrap_argv(
    env: &orbit_common::Env,
    profile: &ResolvedFsProfile,
    program: &str,
    args: &[String],
    cwd: Option<&Path>,
    managed_worktree: bool,
) -> Result<LinuxBwrapPlan, OrbitError> {
    let command = LinuxBwrapCommand {
        program,
        args,
        cwd,
        managed_worktree,
    };
    compile_plan(env, profile, &command, None, None)
}

fn compile_plan(
    env: &orbit_common::Env,
    profile: &ResolvedFsProfile,
    command: &LinuxBwrapCommand<'_>,
    mask: Option<&LinuxBwrapMask>,
    scope: Option<&WorkspaceWriteScope>,
) -> Result<LinuxBwrapPlan, OrbitError> {
    compile_plan_with_credentials(
        env,
        profile,
        command,
        mask,
        &host_credential_denies(env),
        || read_host_mountinfo("credential locations"),
        scope,
    )
}

/// [`compile_plan`] with the credential locations to mask passed explicitly,
/// so the placement can be exercised against a fixture home instead of the
/// host account's.
pub(super) fn compile_plan_with_credentials(
    env: &orbit_common::Env,
    profile: &ResolvedFsProfile,
    command: &LinuxBwrapCommand<'_>,
    mask: Option<&LinuxBwrapMask>,
    credentials: &[CredentialReadDeny],
    mounts: impl FnOnce() -> Result<Vec<MountEntry>, OrbitError>,
    scope: Option<&WorkspaceWriteScope>,
) -> Result<LinuxBwrapPlan, OrbitError> {
    compile_plan_with_namespace(
        env,
        profile,
        command,
        mask,
        (credentials, mounts),
        scope,
        super::root::base_namespace_args()?,
    )
}

fn compile_plan_with_namespace(
    env: &orbit_common::Env,
    profile: &ResolvedFsProfile,
    command: &LinuxBwrapCommand<'_>,
    mask: Option<&LinuxBwrapMask>,
    credential_inputs: (
        &[CredentialReadDeny],
        impl FnOnce() -> Result<Vec<MountEntry>, OrbitError>,
    ),
    scope: Option<&WorkspaceWriteScope>,
    namespace: Vec<String>,
) -> Result<LinuxBwrapPlan, OrbitError> {
    let (credentials, mounts) = credential_inputs;
    let LinuxBwrapCommand {
        program,
        args,
        cwd,
        managed_worktree,
    } = *command;
    let compiled = CompiledModifyRules::compile(profile)?;
    if let Some(scope) = scope {
        validate_workspace_write_prefixes(profile, scope)?;
    }
    let expanded = expand_each_rule(
        profile
            .modify
            .iter()
            .map(|rule| rule.strip_prefix('!').unwrap_or(rule))
            .filter(|body| !is_exact_or_subtree(body)),
    )?;
    let mut out = namespace;
    let mut dropped_grants = Vec::new();
    let mut mount_sources = Vec::new();
    let cwd = cwd
        .map(|cwd| canonical_existing(cwd, "sandbox cwd"))
        .transpose()?;
    if let Some(cwd) = &cwd {
        append_git_metadata_mounts(&mut out, cwd, &mut mount_sources)?;
    }
    let writable_roots = positive_mount_roots(profile, &expanded, scope)?;
    let mut anchors = BTreeSet::new();
    let mut scratch_anchors = BTreeSet::new();
    for denied in profile
        .modify
        .iter()
        .filter_map(|rule| rule.strip_prefix('!'))
    {
        for path in mount_paths_for_rule(denied, false, &expanded, None)? {
            for ancestor in path.ancestors().skip(1) {
                if writable_roots.iter().any(|root| ancestor.starts_with(root)) {
                    anchors.insert(ancestor.to_path_buf());
                } else if ancestor.starts_with("/tmp") && ancestor != Path::new("/tmp") {
                    scratch_anchors.insert(ancestor.to_path_buf());
                }
            }
        }
    }
    // Bubblewrap creates missing mount parents on the private /tmp tmpfs.
    // Those scaffold entries are writable even without a positive rule, so a
    // leaf could rename a denied path's ancestor or plant redirects there.
    // Restore them read-only, parent first, before granting any child writes.
    // Keep /tmp itself private and writable for ordinary process scratch.
    for anchor in scratch_anchors {
        push_mount(&mut out, "--ro-bind", &anchor);
    }
    // Before any policy mount, so a policy deny that covers one of these paths
    // is still emitted afterwards and still wins. A profile with no positive
    // modify rule gains no writable bind at all, cargo caches included.
    if profile_grants_write(profile) {
        append_cargo_download_cache_mounts(&mut out, cargo_home_dir(env).as_deref());
    }
    for (index, rule) in profile.modify.iter().enumerate() {
        if rule.starts_with('!') || is_narrow_reallow(&profile.modify[..index], rule) {
            continue;
        }
        for path in mount_paths_for_rule(rule, true, &expanded, scope)? {
            push_mount(&mut out, "--bind", &path);
        }
    }
    // Bind every writable ancestor entry of an existing deny before applying
    // restrictions. Linux permits renaming an ancestor of a mount; making each
    // such entry a mountpoint prevents moving it aside to replace the path.
    for anchor in anchors {
        let rendered = anchor.display().to_string();
        let already_mounted = out
            .windows(3)
            .any(|args| args[0] == "--bind" && args[1] == rendered && args[2] == rendered);
        if !already_mounted {
            push_mount(&mut out, "--bind", &anchor);
        }
    }

    for (index, rule) in profile.modify.iter().enumerate() {
        if let Some(denied) = rule.strip_prefix('!') {
            let paths = mount_paths_for_rule(denied, false, &expanded, None)?;
            // A missing exact/subtree root cannot receive a read-only mount.
            // A direct invocation has no post-run guard to catch its creation.
            if !managed_worktree
                && overlaps_writable_root(denied, &writable_roots)
                && (!is_exact_or_subtree(denied) || paths.is_empty())
            {
                let reason = if paths.is_empty() && is_exact_or_subtree(denied) {
                    "absent"
                } else {
                    "non-subtree"
                };
                return Err(OrbitError::PolicyDenied(format!(
                    "linux-bwrap cannot enforce {reason} denyModify `{denied}` for a direct invocation; use a managed worktree"
                )));
            }
            // A dangling match has nothing to `--ro-bind`, and its target
            // may be created through it; only the post-run guard sees that.
            if !managed_worktree
                && let Some(dangling) = expanded.get(denied).and_then(|matches| {
                    matches
                        .iter()
                        .find(|entry| entry.target.resolved().is_none())
                })
            {
                return Err(OrbitError::PolicyDenied(format!(
                    "linux-bwrap cannot enforce denyModify `{denied}` over dangling link `{}` for a direct invocation; use a managed worktree",
                    dangling.entry.display()
                )));
            }
            for path in paths {
                push_mount(&mut out, "--ro-bind", &path);
            }
        } else if is_narrow_reallow(&profile.modify[..index], rule) {
            let Some(anchor) = exact_or_subtree_root(rule) else {
                continue;
            };
            if !compiled.grants_write(&anchor) {
                continue;
            }
            let paths = mount_paths_for_rule(rule, false, &expanded, scope)?;
            if paths.is_empty() {
                dropped_grants.push(UnsatisfiedWriteGrant {
                    rule: rule.clone(),
                    anchor,
                    reason: "no path on disk matches the rule, so Bubblewrap has nothing to bind and the grant stays under the surrounding read-only mount".to_string(),
                });
                continue;
            }
            for path in paths {
                push_mount(&mut out, "--bind", &path);
            }
        }
    }

    let _build_source = if let Some(cwd) = &cwd
        && managed_worktree
        && cwd_is_writable_root(cwd, &writable_roots)
    {
        append_stable_toolchain_mounts(&mut out, cwd, &compiled)?
    } else {
        None
    };
    // After every policy mount and alias bind, so none of them can expose a
    // masked location again.
    if let Some(mask) = mask {
        append_mask_mounts(&mut out, mask)?;
    }
    // Include the caller's sentinel binds in the alias check too: a sentinel
    // sourced inside a mandatory mask must never expose its host contents.
    append_credential_masks(&mut out, credentials, mounts)?;
    // Mask validation inspects pathname binds. Substitute the held cache
    // directory only after those checks have seen its source and destination.
    #[cfg(unix)]
    if let Some(source) = _build_source {
        for index in 0..out.len().saturating_sub(2) {
            if out[index + 2] == LINUX_STABLE_BUILD_MOUNT {
                let option = match out[index].as_str() {
                    "--bind" => "--bind-fd",
                    "--ro-bind" => "--ro-bind-fd",
                    _ => continue,
                };
                // Bubblewrap consumes each mount descriptor when it applies
                // that operation. Overlay replays need their own copies.
                let opened = source.try_clone().map_err(|error| {
                    OrbitError::Execution(format!("retain build-cache mount source: {error}"))
                })?;
                let opened = prepare_mount_source(Arc::new(opened))?;
                out[index] = option.to_string();
                out[index + 1] = opened.as_raw_fd().to_string();
                mount_sources.push(opened);
            }
        }
    }
    if let Some(cwd) = cwd {
        // Keep the provider agent on the real worktree path. rustc cache-key
        // cwd normalization belongs in scripts/build/rustc-compiler-cache.sh, which
        // chdirs onto LINUX_STABLE_WORKSPACE_MOUNT only for compiler invocations.
        out.push("--chdir".to_string());
        out.push(cwd.display().to_string());
    }
    out.push("--".to_string());
    out.push(program.to_string());
    out.extend(args.iter().cloned());

    // Only a managed worktree carries a post-run guard: a direct invocation
    // refused every overlapping deny that could not be mounted at spawn.
    let post_run_guard = if managed_worktree {
        LinuxBwrapPostRunGuard::from_expansion(profile, &expanded)
    } else {
        None
    };

    Ok(LinuxBwrapPlan {
        wrapper: bwrap_program_for_audit().to_string(),
        args: out,
        dropped_grants,
        mount_sources,
        mount_evidence: Vec::new(),
        post_run_guard,
    })
}

/// Compile a plan whose selected writable mount sources are descriptor-backed.
///
/// The authority descriptors name the validated objects even if their host
/// paths are subsequently replaced. Bubblewrap receives only inherited
/// `--bind-fd` sources for those grants; a missing matching bind fails
/// closed because the runtime authority would otherwise be silently unused.
///
/// `mask`, when given, follows policy mounts; mandatory credential and runtime
/// masks follow it. A masked directory or file reachable through another path
/// refuses the plan (see [`LinuxBwrapMask`]).
pub fn compile_linux_bwrap_argv_with_authority(
    env: &orbit_common::Env,
    profile: &ResolvedFsProfile,
    command: &LinuxBwrapCommand<'_>,
    authority: Vec<LinuxBwrapMountAuthority>,
    mask: Option<&LinuxBwrapMask>,
) -> Result<LinuxBwrapPlan, OrbitError> {
    compile_linux_bwrap_scoped_argv(env, profile, command, authority, mask, None)
}

/// Compile a Bubblewrap plan with workspace policy grants checked separately
/// from host-owned grants.
pub fn compile_linux_bwrap_scoped_argv(
    env: &orbit_common::Env,
    profile: &ResolvedFsProfile,
    command: &LinuxBwrapCommand<'_>,
    authority: Vec<LinuxBwrapMountAuthority>,
    mask: Option<&LinuxBwrapMask>,
    scope: Option<&WorkspaceWriteScope>,
) -> Result<LinuxBwrapPlan, OrbitError> {
    let plan = compile_plan(env, profile, command, mask, scope)?;
    apply_authority(plan, authority, scope)
}

/// Compile a render-only plan with host entries elided for portable goldens.
/// Never use this test-support function to launch a sandbox.
#[cfg(all(feature = "test-support", target_os = "linux"))]
pub fn compile_linux_bwrap_golden_argv(
    env: &orbit_common::Env,
    profile: &ResolvedFsProfile,
    command: &LinuxBwrapCommand<'_>,
    authority: Vec<LinuxBwrapMountAuthority>,
    mask: Option<&LinuxBwrapMask>,
    scope: Option<&WorkspaceWriteScope>,
) -> Result<LinuxBwrapPlan, OrbitError> {
    let plan = compile_plan_with_namespace(
        env,
        profile,
        command,
        mask,
        (&host_credential_denies(env), || {
            read_host_mountinfo("credential locations")
        }),
        scope,
        super::root::golden_namespace_args()?,
    )?;
    apply_authority(plan, authority, scope)
}

/// A second descriptor for the object `source` names. It is opened as a path,
/// so closing it releases no lock this process holds on the file.
#[cfg(unix)]
fn reopen_mount_source(source: &File) -> Result<File, OrbitError> {
    #[cfg(target_os = "linux")]
    let again = {
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
            .open(format!("/proc/self/fd/{}", source.as_raw_fd()))
    };
    // Other targets only render the plan for tests.
    #[cfg(not(target_os = "linux"))]
    let again = source.try_clone();
    again.map_err(|error| {
        OrbitError::Execution(format!("retain Linux runtime grant descriptor: {error}"))
    })
}

fn apply_authority(
    mut plan: LinuxBwrapPlan,
    authority: Vec<LinuxBwrapMountAuthority>,
    scope: Option<&WorkspaceWriteScope>,
) -> Result<LinuxBwrapPlan, OrbitError> {
    for grant in authority {
        let source = prepare_mount_source(grant.source)?;
        #[cfg(unix)]
        let source_fd = source.as_raw_fd();
        #[cfg(unix)]
        let metadata = source.metadata().map_err(|error| {
            OrbitError::Execution(format!(
                "inspect Linux runtime grant descriptor for `{}`: {error}",
                grant.destination.display()
            ))
        })?;
        let rendered = grant.destination.display().to_string();
        let mut replaced = false;
        // Bubblewrap consumes a descriptor with the mount that names it, so
        // every mount after the first opens its own.
        let mut spent = false;
        // Arguments after `--` belong to the command, not to Bubblewrap.
        let options_end = plan
            .args
            .iter()
            .position(|arg| arg == "--")
            .unwrap_or(plan.args.len());
        for index in 0..options_end.saturating_sub(2) {
            if plan.args[index + 1] != rendered {
                continue;
            }
            // The grant's own mount, and every mount that repeats it: at
            // another path, or read-only over itself.
            let own = plan.args[index + 2] == rendered;
            let option = match plan.args[index].as_str() {
                "--bind" => "--bind-fd",
                "--ro-bind" => "--ro-bind-fd",
                _ => continue,
            };
            plan.args[index] = option.to_string();
            // The retained File reserves this exact descriptor while Command
            // builds its pipes. Rendering that descriptor here keeps argv and
            // child inheritance on one source of truth.
            #[cfg(unix)]
            {
                if spent {
                    let again = prepare_mount_source(Arc::new(reopen_mount_source(&source)?))?;
                    plan.args[index + 1] = again.as_raw_fd().to_string();
                    plan.mount_sources.push(again);
                } else {
                    plan.args[index + 1] = source_fd.to_string();
                }
            }
            spent = true;
            replaced |= own && option == "--bind-fd";
        }
        if !replaced {
            return Err(OrbitError::PolicyDenied(format!(
                "validated Linux runtime grant `{}` had no writable mount in the final sandbox plan",
                grant.destination.display()
            )));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;

            plan.mount_evidence.push(LinuxBwrapMountEvidence {
                destination: grant.destination,
                source_fd,
                device: metadata.dev(),
                inode: metadata.ino(),
            });
        }
        plan.mount_sources.push(source);
    }
    #[cfg(target_os = "linux")]
    if let Some(scope) = scope {
        super::mounts::pin_workspace_mounts(&mut plan, scope)?;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = scope;
    Ok(plan)
}

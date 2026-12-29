use orbit_types::plugin::escape_terminal_control;
use std::borrow::Cow;
use std::path::Component;

use super::*;

impl PluginBackendSpec {
    /// Validate the follow selection at consent against the profile the
    /// installed plugin can use in this workspace.
    pub fn validate_followed_programs(
        &self,
        env: &orbit_common::Env,
        workspace_root: Option<&Path>,
        programs: &PluginProgramGrants,
    ) -> Result<BTreeMap<String, PathBuf>, OrbitError> {
        if programs.followed_programs.is_empty() {
            return Ok(programs.programs.clone());
        }
        let profile = self.sandbox_base_profile(env, workspace_root)?;
        self.resolve_followed_programs(&profile, programs)
    }

    /// Resolve the original symlinks using the full plugin write boundary.
    /// The broker, if present, can only narrow that boundary for this call.
    pub(crate) fn prepared_program_spec(
        &self,
        ctx: &ToolContext,
    ) -> Result<Cow<'_, Self>, OrbitError> {
        if self.followed_programs.is_empty() {
            return Ok(Cow::Borrowed(self));
        }
        let workspace = ctx
            .brokered_caller
            .as_ref()
            .map(|caller| caller.worktree.as_path())
            .or(ctx.workspace_root.as_deref());
        let profile = self.sandbox_base_profile(&ctx.env, workspace)?;
        let paths = match &self.program_grant_store.0 {
            Some(store) => store.refresh(self, &profile)?,
            None => self.resolve_followed_programs(&profile, &self.loaded_program_grants())?,
        };
        let mut prepared = self.clone();
        prepared.program_paths = paths;
        prepared.followed_programs.clear();
        Ok(Cow::Owned(prepared))
    }

    /// Compare the identity of consent, allowing the current target of a
    /// followed link to differ from the registry's loaded snapshot.
    pub fn matches_program_grants(&self, witnessed: &PluginProgramGrants) -> bool {
        self.followed_programs == witnessed.followed_programs
            && self.programs.iter().all(|program| {
                if self.followed_programs.contains_key(program) {
                    witnessed.programs.contains_key(program)
                } else {
                    self.program_paths.get(program) == witnessed.programs.get(program)
                }
            })
    }

    /// Resolve the followed grants in one witness snapshot. Callers publishing
    /// a snapshot hold the namespace lock from read through publication.
    pub fn resolve_followed_programs(
        &self,
        profile: &PluginSandboxProfile,
        grants: &PluginProgramGrants,
    ) -> Result<BTreeMap<String, PathBuf>, OrbitError> {
        let mut paths = grants.programs.clone();
        for (name, link) in &grants.followed_programs {
            if self.programs.contains(name) {
                let target =
                    self.followed_target(profile, name, link, &grants.followed_programs)?;
                paths.insert(name.clone(), target);
            }
        }
        Ok(paths)
    }

    /// Project what a call would run without updating consent or program links.
    pub fn inspect_programs(
        &self,
        env: &orbit_common::Env,
        workspace_root: Option<&Path>,
    ) -> Vec<PluginProgramStatus> {
        if self.followed_programs.is_empty() {
            return self.program_statuses();
        }
        let profile = self.sandbox_base_profile(env, workspace_root);
        self.programs
            .iter()
            .map(|name| {
                let Some(link) = self.followed_programs.get(name) else {
                    return programs::program_status(
                        name,
                        &self.program_paths,
                        &self.global_root,
                        &self.state_dir,
                    );
                };
                let target = match &profile {
                    Ok(profile) => {
                        self.followed_target(profile, name, link, &self.followed_programs)
                    }
                    Err(error) => Err(OrbitError::PolicyDenied(error.to_string())),
                };
                let (path, problem) = match target {
                    Ok(target) => (Some(target), None),
                    Err(OrbitError::PolicyDenied(reason)) => (None, Some(reason)),
                    Err(error) => (None, Some(error.to_string())),
                };
                PluginProgramStatus {
                    name: name.clone(),
                    path,
                    follow_link: Some(link.clone()),
                    problem,
                    resolves_to: None,
                }
            })
            .collect()
    }

    fn loaded_program_grants(&self) -> PluginProgramGrants {
        PluginProgramGrants {
            programs: self.program_paths.clone(),
            followed_programs: self.followed_programs.clone(),
        }
    }

    fn followed_target(
        &self,
        profile: &PluginSandboxProfile,
        name: &str,
        link: &Path,
        followed: &BTreeMap<String, PathBuf>,
    ) -> Result<PathBuf, OrbitError> {
        let refuse = |reason: &str| {
            let plugin = &self.provenance.name;
            let step = programs::follow_step(plugin, followed.keys().map(String::as_str));
            let name = escape_terminal_control(name);
            let reason = escape_terminal_control(reason);
            OrbitError::PolicyDenied(format!(
                "plugin '{plugin}' cannot follow program '{name}': {reason}; use a link and \
                  executable outside plugin-writable and unreadable paths, then {step}, or enable \
                  without --follow to pin it"
            ))
        };
        if profile.unsandboxed {
            return Err(refuse(
                "the backend is unsandboxed and can write its own link",
            ));
        }
        if !programs::is_bare_program_name(name) || !link.is_absolute() {
            return Err(refuse(
                "a followed program needs an absolute PATH symlink for a bare name",
            ));
        }

        let directories: Vec<_> = profile
            .write_folders
            .iter()
            .map(|folder| folder.granted.clone())
            .collect();
        let files: Vec<_> = profile
            .write_files
            .iter()
            .map(|path| physical_with_missing_tail(path))
            .collect();
        let denies: Vec<_> = profile
            .read_denies
            .iter()
            .map(|path| physical_with_missing_tail(path))
            .collect();
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let credentials = orbit_exec::default_credential_read_denies(&profile.process_env);
        let own_state = physical_with_missing_tail(&self.state_dir);

        let check = |path: &Path, is_link: bool| {
            #[cfg(target_os = "macos")]
            let ambient_write = orbit_exec::macos_plugin_implicit_write_paths(
                &profile.process_env,
                path,
                !directories.is_empty() || !files.is_empty(),
            )
            .iter()
            .any(|root| {
                matches_root(path, &physical_with_missing_tail(root)) || path.starts_with(root)
            });
            #[cfg(not(target_os = "macos"))]
            let ambient_write = false;

            if ambient_write
                || directories.iter().any(|root| matches_root(path, root))
                || files.iter().any(|file| same_entry(path, file))
            {
                return Err(format!("{} is plugin-writable", path.display()));
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            if credentials
                .iter()
                .any(|root| matches_root(path, &physical_with_missing_tail(root)))
            {
                return Err(format!(
                    "{} is in an unreadable credential path",
                    path.display()
                ));
            }
            if (is_link || !path.starts_with(&own_state))
                && denies.iter().any(|root| matches_root(path, root))
            {
                // Permit walking down to the plugin's own readable state;
                // the link itself may never live beneath the denied tree.
                if is_link || !own_state.starts_with(path) {
                    return Err(format!("{} is in unreadable Orbit state", path.display()));
                }
            }
            Ok(())
        };

        let parent = link
            .parent()
            .ok_or_else(|| refuse("the recorded link has no parent"))?;
        let leaf = link
            .file_name()
            .ok_or_else(|| refuse("the recorded link has no name"))?;
        let parent = resolve_checked_path(parent, &check, 0).map_err(|reason| refuse(&reason))?;
        let entry = parent.join(leaf);
        check(&entry, true).map_err(|reason| refuse(&reason))?;
        if !std::fs::symlink_metadata(&entry).is_ok_and(|metadata| metadata.is_symlink()) {
            return Err(refuse(&format!(
                "{} is no longer a symbolic link",
                entry.display()
            )));
        }
        let target = resolve_checked_path(&entry, &check, 0).map_err(|reason| refuse(&reason))?;
        if let Some(problem) =
            programs::recorded_program_problem(&target, &self.global_root, &self.state_dir)
        {
            return Err(refuse(&problem));
        }
        Ok(target)
    }
}

fn matches_root(path: &Path, root: &Path) -> bool {
    path.starts_with(root) || same_entry(path, root)
}

// Path spelling alone does not identify an entry on a case-folding volume.
fn same_entry(path: &Path, root: &Path) -> bool {
    if path == root {
        return true;
    }
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(path), Ok(root)) = (
            std::fs::symlink_metadata(path),
            std::fs::symlink_metadata(root),
        ) {
            return path.dev() == root.dev() && path.ino() == root.ino();
        }
    }
    false
}

/// Walk every visible hop before reading it, including aliases of the PATH
/// entry's parent and aliases used by a relative or absolute link target.
fn resolve_checked_path(
    path: &Path,
    check: &impl Fn(&Path, bool) -> Result<(), String>,
    depth: u32,
) -> Result<PathBuf, String> {
    if depth == 40 {
        return Err(format!("{} has too many symbolic links", path.display()));
    }
    let mut physical = PathBuf::from("/");
    let mut remaining = path.components();
    while let Some(component) = remaining.next() {
        match component {
            Component::RootDir | Component::CurDir => continue,
            Component::ParentDir => {
                physical.pop();
                continue;
            }
            Component::Normal(part) => physical.push(part),
            Component::Prefix(_) => return Err(format!("{} is not a Unix path", path.display())),
        }
        check(&physical, false)?;
        let metadata = std::fs::symlink_metadata(&physical)
            .map_err(|error| format!("{}: {error}", physical.display()))?;
        #[cfg(unix)]
        if !metadata.is_dir() {
            use std::os::unix::fs::MetadataExt;
            if metadata.nlink() != 1 {
                return Err(format!(
                    "{} has more than one hard link",
                    physical.display()
                ));
            }
        }
        if metadata.is_symlink() {
            check(&physical, true)?;
            let target = std::fs::read_link(&physical)
                .map_err(|error| format!("{}: {error}", physical.display()))?;
            physical.pop();
            physical.push(target);
            physical.push(remaining.as_path());
            return resolve_checked_path(&physical, check, depth + 1);
        }
    }
    Ok(physical)
}

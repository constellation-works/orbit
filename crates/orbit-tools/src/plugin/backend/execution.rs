use orbit_common::env_vars;
use orbit_common::security::child_env::{allowlisted_child_env, env_pair, upsert_env};

use super::model::wildcard_spelling;
use super::write_folder::{WriteFolder, moved, refuse_writable_tree_symlink_escape};
use super::*;
use crate::plugin::loader;
use crate::{DeterministicStepPrograms, ToolCaller};

/// Whether a child environment also writes the host program-link directory.
enum ProgramLinks {
    /// Create, repoint and prune links so a returned `PATH` entry exists.
    Materialize,
    /// Name the link directory without writing it.
    Observe,
}

impl PluginBackendSpec {
    pub fn granted(&self, grant: PluginGrant) -> bool {
        self.grants.contains(grant)
    }

    /// The effective timeout for one call, capped by the host ceiling.
    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
            .unwrap_or(TIMEOUT_SLOW_MS)
            .min(PLUGIN_TIMEOUT_CEILING_MS)
    }

    /// The effective section rendered for text surfaces: manifest templates
    /// and the dashboard tiles that show what the plugin runs with.
    pub fn config_values(&self) -> BTreeMap<String, String> {
        self.config.rendered_values()
    }

    pub(crate) fn template_vars(
        &self,
        workspace_root: Option<&Path>,
    ) -> Result<PluginTemplateVars, PluginManifestError> {
        let workspace = workspace_root
            .map(|path| rule_folder("{{workspace}}", "workspace root", path))
            .transpose()?;
        Ok(PluginTemplateVars {
            workspace,
            plugin_root: rule_folder("{{plugin_root}}", "plugin root", &self.plugin_root)?,
            plugin_state: rule_folder("{{plugin_state}}", "plugin state folder", &self.state_dir)?,
            config: self.config.rendered_values(),
        })
    }

    /// Refuses when filesystem rules cannot name the plugin's own folders or
    /// `workspace_root`.
    pub(super) fn refuse_unnameable_folders(
        &self,
        workspace_root: Option<&Path>,
    ) -> Result<(), OrbitError> {
        self.template_vars(workspace_root)
            .map(drop)
            .map_err(plugin_refusal)
    }

    /// The manifest's `fs.write_files` entries rendered for a call made from
    /// `workspace_root`, before any operator scoping or file admission. The
    /// conformance run uses it to create the files its scratch workspace
    /// lacks, so an exact-file grant can be exercised there.
    pub fn rendered_manifest_write_files(
        &self,
        workspace_root: Option<&Path>,
    ) -> Result<Vec<PathBuf>, OrbitError> {
        let vars = self.template_vars(workspace_root).map_err(plugin_refusal)?;
        Ok(
            render_fs_roots(&self.permissions.fs, &self.plugin_root, &vars)
                .map_err(plugin_refusal)?
                .write_files,
        )
    }

    /// The filesystem and network boundary for a call made from
    /// `workspace_root`: the manifest's fs paths rendered, plus the plugin
    /// root itself, which holds the backend the child must execute.
    pub fn sandbox_profile(
        &self,
        _process_env: &orbit_common::Env,
        workspace_root: Option<&Path>,
    ) -> Result<PluginSandboxProfile, OrbitError> {
        let mut profile = self.sandbox_base_profile(_process_env, workspace_root)?;
        let programs = self.inspect_programs(_process_env, workspace_root);
        let has_link = programs.iter().any(|program| {
            program.granted() && super::programs::is_bare_program_name(&program.name)
        });
        for program in programs {
            match (&program.path, &program.problem) {
                (Some(path), None) => {
                    if !profile.read.contains(path) {
                        profile.read.push(path.clone());
                    }
                }
                (_, problem) => tracing::warn!(
                    target: "orbit.tools.plugin",
                    plugin = %self.provenance.name,
                    program = %program.name,
                    problem = problem.as_deref().unwrap_or_default(),
                    "plugin declares a program the sandbox will not grant; re-run `orbit plugin enable` once it resolves",
                ),
            }
        }
        let dir = self.program_link_dir();
        if has_link && !profile.read.contains(&dir) {
            profile.read.push(dir);
        }
        // The child's own state tree, re-allowed inside the denied
        // `state/plugins/` on every profile: the one directory the standard
        // gives a plugin for durable state stays readable to it and to no
        // other plugin. Writing it is still the `fs.write` grant's decision
        // above; this only keeps the carve-out from taking a plugin's own
        // state away from it.
        if !profile.read.contains(&self.state_dir) {
            profile.read.push(self.state_dir.clone());
        }
        Ok(profile)
    }

    pub(super) fn sandbox_base_profile(
        &self,
        _process_env: &orbit_common::Env,
        workspace_root: Option<&Path>,
    ) -> Result<PluginSandboxProfile, OrbitError> {
        let vars = self.template_vars(workspace_root).map_err(plugin_refusal)?;
        let roots = render_fs_roots(&self.permissions.fs, &self.plugin_root, &vars)
            .map_err(plugin_refusal)?;
        // The operator's roots, rendered under the manifest's own rule. They
        // narrow both lists: one `--grant fs=<roots>` scopes reads and writes
        // together, because a root a plugin may read is the same kind of
        // decision as one it may write.
        let granted_roots = match self.grants.fs_roots() {
            Some(declared) => Some(
                render_root_list(declared, &vars, &self.plugin_root, "--grant fs")
                    .map_err(plugin_refusal)?,
            ),
            None => None,
        };
        let read_denies: Vec<PathBuf> = PLUGIN_GLOBAL_READ_DENY_DIRS
            .iter()
            .map(|relative| self.global_root.join(relative))
            .collect();
        let mut dropped = Vec::new();
        let mut read = vec![self.plugin_root.clone()];
        let scoped_read = if self.granted(PluginGrant::Fs) {
            scope_fs_roots(
                &roots.read,
                &self.permissions.fs.read,
                granted_roots.as_deref(),
                "spec.permissions.fs.read",
                &mut dropped,
            )
        } else {
            Vec::new()
        };
        let scoped_write = if self.granted(PluginGrant::Fs) {
            scope_fs_roots(
                &roots.write,
                &self.permissions.fs.write,
                granted_roots.as_deref(),
                "spec.permissions.fs.write",
                &mut dropped,
            )
        } else {
            Vec::new()
        };
        let scoped_files = if self.granted(PluginGrant::Fs) {
            scope_fs_files(
                &roots.write_files,
                &self.permissions.fs.write_files,
                granted_roots.as_deref(),
                "spec.permissions.fs.write_files",
                &mut dropped,
            )
        } else {
            Vec::new()
        };
        for root in &dropped {
            tracing::warn!(
                target: "orbit.tools.plugin",
                plugin = %self.provenance.name,
                field = %root.field,
                requested = %root.declared,
                "plugin requests a filesystem root outside the roots this host granted; it is \
                 not on the sandbox profile. Re-run `orbit plugin enable` with a `--grant \
                 fs=<root>` list covering it if the access is intended.",
            );
        }
        // Run on the *effective* roots, not the requested ones: narrowing can
        // only shrink a tree, but the granted side supplies the path when it
        // is the narrower one, so this is the last point at which a protected
        // path could reach the profile.
        for (root, exact_file) in scoped_write
            .iter()
            .map(|root| (root, false))
            .chain(scoped_files.iter().map(|root| (root, true)))
        {
            let check = if exact_file {
                loader::fs_write_file_covers
            } else {
                loader::fs_write_root_covers
            };
            if let Some(protected) = check(
                &root.physical,
                &self.plugin_root,
                &self.global_root,
                &self.state_dir,
                workspace_root,
            ) {
                return Err(plugin_refusal(PluginManifestError::new(
                    root.field.clone(),
                    format!(
                        "'{}' grants write access to the {protected}; a plugin cannot request \
                         writes to its own install tree or anywhere beneath Orbit's global root \
                         except its own plugin state tree, or to workspace metadata `.orbit` / `.git`",
                        root.declared
                    ),
                )));
            }
        }
        for root in &scoped_write {
            refuse_wildcard_write_folder(&root.field, &root.declared, &root.path, &root.physical)
                .map_err(plugin_refusal)?;
        }
        // A plugin that can write a tree (its own state, a granted write
        // folder, or the workspace) could plant a symbolic link there on one
        // run and have the next start resolve a child entry onto an arbitrary
        // existing host folder. Refuse any entry that leaves such a tree
        // through a symbolic link found inside it, while leaving operator-made
        // links outside those trees intact.
        let mut writable_trees = vec![physical_with_missing_tail(&self.state_dir)];
        for root in &scoped_write {
            if !writable_trees.contains(&root.physical) {
                writable_trees.push(root.physical.clone());
            }
        }
        let mut write_check_trees = writable_trees.clone();
        if let Some(workspace) = workspace_root.map(physical_with_missing_tail)
            && !write_check_trees.contains(&workspace)
        {
            write_check_trees.push(workspace);
        }
        for root in &scoped_write {
            refuse_writable_tree_symlink_escape(
                &root.field,
                &root.declared,
                &root.path,
                &root.physical,
                &write_check_trees,
            )
            .map_err(plugin_refusal)?;
        }
        for root in scoped_read {
            // Both platforms grant a read root that sits *inside* a
            // denied tree — that is how the host hands a child its own
            // record — so a manifest root there would buy back another
            // plugin's state, session or witness. Only the host names
            // those re-allows; a manifest root inside a denied tree is
            // dropped unless it is within this plugin's own state.
            if self.inside_foreign_denied_tree(&root.path, &read_denies) {
                tracing::warn!(
                    target: "orbit.tools.plugin",
                    plugin = %self.provenance.name,
                    field = %root.field,
                    requested = %root.declared,
                    "plugin requests a read root inside host-owned Orbit state (another \
                     plugin's state, the callback sessions or the grant witnesses); it is \
                     not on the sandbox profile and no grant can add it",
                );
                continue;
            }
            refuse_writable_tree_symlink_escape(
                &root.field,
                &root.declared,
                &root.path,
                &root.physical,
                &writable_trees,
            )
            .map_err(plugin_refusal)?;
            read.push(root.path);
        }
        let write_folders = scoped_write
            .into_iter()
            .map(|root| WriteFolder {
                requested: root.path,
                granted: root.physical,
            })
            .collect();
        // Each manifest file resolves to the physical file the kernel will
        // check: itself, or the in-workspace target of a final symlink.
        let manifest_write_files = scoped_files
            .into_iter()
            .map(|root| {
                let granted = super::write_file::resolve(&root.path, workspace_root)?;
                if granted != root.physical {
                    return Err(moved("write_files", &root.path, &granted, &root.physical));
                }
                Ok(super::write_file::ManifestWriteFile {
                    requested: root.path,
                    granted,
                    workspace_root: workspace_root.map(Path::to_path_buf),
                })
            })
            .collect::<Result<Vec<_>, OrbitError>>()?;
        let mut write_files: Vec<PathBuf> = Vec::new();
        for file in &manifest_write_files {
            if !write_files.contains(&file.granted) {
                write_files.push(file.granted.clone());
            }
        }
        if self.granted(PluginGrant::OrbitTools) {
            // The callback's nested `orbit` reads Orbit's roots to resolve
            // its workspace, registry and session, and hands the call to the
            // host that spawned the backend, which runs it and writes every
            // store. So the grant opens the roots for reading and nothing
            // beneath them for writing: no store, log, lock or sidecar.
            read.push(self.global_root.clone());
            // Its own witness, and no other plugin's: the nested `orbit tool
            // run` verifies the grants recorded for this plugin before it
            // registers the row, and the witness directory itself is denied
            // above. A confined child therefore cannot read what any other
            // plugin was authorized for [ORB-12798].
            read.push(
                self.global_root
                    .join(plugin_grant_witness_relative(&self.provenance.name)),
            );
            if let Some(workspace_root) = workspace_root {
                read.push(workspace_root.join(".orbit"));
            }
            // Before it opens anything, the nested `orbit` reads the product
            // marker in every physical ancestor of its roots. An ancestor
            // outside the read roots above — an Orbit root nested under
            // another Orbit tree, such as a managed worktree inside its
            // repository's `.orbit/state/worktrees/` — would otherwise refuse
            // the callback with EACCES. Each marker that exists is granted as
            // a single file; its directory stays unreadable.
            let marker_bases = std::iter::once(self.global_root.clone())
                .chain(workspace_root.map(|root| root.join(".orbit")));
            for marker in orbit_product_markers_above_roots(marker_bases) {
                if !read.contains(&marker) {
                    read.push(marker);
                }
            }
        }
        let network = if self.granted(PluginGrant::Network) {
            self.permissions.network
        } else {
            PluginNetworkPermission::None
        };
        Ok(PluginSandboxProfile {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            process_env: _process_env.clone(),
            read,
            read_denies,
            state_dir: self.state_dir.clone(),
            write_folders,
            write_files,
            manifest_write_files,
            // The whole host-materialized prefix set, stated once: the
            // selected workspace and this plugin's own state tree. Nothing
            // here is a wider tree than the grant it serves, and nothing
            // under the global root but that state tree is a prefix.
            materialization_roots: workspace_root
                .into_iter()
                .map(Path::to_path_buf)
                .chain(std::iter::once(self.state_dir.clone()))
                .collect(),
            network,
            caller_read_exclusions: Vec::new(),
            caller_write_rules: Vec::new(),
            unsandboxed: self.sandbox == PluginSandbox::None
                && self.granted(PluginGrant::Unsandboxed),
        })
    }

    /// Bound what the plugin may spawn by who chose the call (§4.3).
    ///
    /// For an agent or unattested caller, a context that restricts programs
    /// (an activity-scoped run) bounds it: every program the manifest declares
    /// must be on the caller's list, checked through the same gate
    /// `proc.spawn` uses. A deterministic step has no agent to bound, so the
    /// operator's grant does instead (`Self::enforce_granted_programs`).
    pub(crate) fn enforce_programs(
        &self,
        ctx: &ToolContext,
        tool_name: &str,
    ) -> Result<(), OrbitError> {
        match &ctx.caller {
            ToolCaller::Agent => {
                for program in &self.programs {
                    enforce_program_allowlist(ctx, tool_name, program)?;
                }
                Ok(())
            }
            ToolCaller::DeterministicStep(step) => self.enforce_granted_programs(step, tool_name),
        }
    }

    /// Every declared program must be granted: recorded at consent, still
    /// the executable recorded there, recorded identically in the witness the
    /// dispatcher re-read for this call, and on the step activity's own
    /// allowlist when it declares one [ORB-13270].
    fn enforce_granted_programs(
        &self,
        step: &DeterministicStepPrograms,
        tool_name: &str,
    ) -> Result<(), OrbitError> {
        let plugin = &self.provenance.name;
        for program in self.programs.iter().map(String::as_str) {
            let refuse = |reason: &str| {
                tracing::warn!(
                    target: "orbit.policy.deny",
                    tool = tool_name,
                    path = program,
                    profile = "plugin.requires.programs",
                    matched_rule = reason,
                );
                Err(OrbitError::PolicyDenied(format!(
                    "program '{program}' is not granted to plugin '{plugin}' for a deterministic \
                     step: {reason}"
                )))
            };
            let followed = self.followed_programs.get(program);
            if followed.is_none()
                && let Some(problem) = super::programs::program_status(
                    program,
                    &self.program_paths,
                    &self.global_root,
                    &self.state_dir,
                )
                .problem
            {
                return refuse(&format!(
                    "{problem}; re-run `orbit plugin enable {plugin}` where it resolves"
                ));
            }
            let witnessed = match &step.witnessed {
                Some(grant) if grant.plugin == *plugin => match &grant.programs {
                    Ok(programs) => programs,
                    Err(reason) => return refuse(reason),
                },
                Some(_) | None => {
                    return refuse("no grant was verified for this call");
                }
            };
            let agrees = witnessed.followed_programs.get(program) == followed
                && match followed {
                    Some(_) => witnessed.programs.contains_key(program),
                    None => witnessed.programs.get(program) == self.program_paths.get(program),
                };
            if !agrees {
                return refuse(&format!(
                    "the grant recorded now differs from the one this plugin was loaded with; \
                     re-run `orbit plugin enable {plugin}` to consent to the current one"
                ));
            }
            if let Some(allowed) = &step.activity_allowed_programs
                && !allowed.iter().any(|entry| entry == program)
            {
                let listed = if allowed.is_empty() {
                    "<no allowed programs>".to_string()
                } else {
                    allowed.join(", ")
                };
                return refuse(&format!("the step's activity allows only [{listed}]"));
            }
        }
        Ok(())
    }

    /// Whether `path` resolves at or beneath a denied tree without resolving
    /// into this plugin's own state tree.
    fn inside_foreign_denied_tree(&self, path: &Path, read_denies: &[PathBuf]) -> bool {
        let path = physical_with_missing_tail(path);
        let own_state = physical_with_missing_tail(&self.state_dir);
        if path.starts_with(&own_state) {
            return false;
        }
        read_denies
            .iter()
            .any(|denied| path.starts_with(physical_with_missing_tail(denied)))
    }

    /// Every declared program beside the path recorded for it at enable time
    /// and whether the sandbox will grant it ([`program_statuses`]).
    pub fn program_statuses(&self) -> Vec<PluginProgramStatus> {
        program_statuses(
            &self.programs,
            &self.program_paths,
            &self.global_root,
            &self.state_dir,
        )
    }

    /// The manifest roots the operator's `fs` scope leaves out, for a surface
    /// that reports them before a call rather than after one
    /// ([`DroppedFsRoot`]).
    ///
    /// Empty whenever `fs` is unscoped or ungranted: the shorthand drops
    /// nothing, and a plugin without the grant has no fs profile to narrow.
    /// A render error is reported as no drops — the call itself refuses on it,
    /// with a better message than a doctor row could give.
    pub fn dropped_fs_roots(&self, workspace_root: Option<&Path>) -> Vec<DroppedFsRoot> {
        if !self.granted(PluginGrant::Fs) {
            return Vec::new();
        }
        let Some(declared) = self.grants.fs_roots() else {
            return Vec::new();
        };
        let Ok(vars) = self.template_vars(workspace_root) else {
            return Vec::new();
        };
        let (Ok(roots), Ok(granted)) = (
            render_fs_roots(&self.permissions.fs, &self.plugin_root, &vars),
            render_root_list(declared, &vars, &self.plugin_root, "--grant fs"),
        ) else {
            return Vec::new();
        };
        let mut dropped = Vec::new();
        scope_fs_roots(
            &roots.read,
            &self.permissions.fs.read,
            Some(&granted),
            "spec.permissions.fs.read",
            &mut dropped,
        );
        scope_fs_roots(
            &roots.write,
            &self.permissions.fs.write,
            Some(&granted),
            "spec.permissions.fs.write",
            &mut dropped,
        );
        scope_fs_files(
            &roots.write_files,
            &self.permissions.fs.write_files,
            Some(&granted),
            "spec.permissions.fs.write_files",
            &mut dropped,
        );
        dropped
    }

    /// The child environment for one call: the allowlisted baseline, the
    /// granted `env_pass` names admitted by the caller, and the Orbit
    /// plugin variables (design §4.2). `tool_name` is absent for a
    /// long-lived `mcp` child, which serves every tool.
    ///
    /// A supplied caller environment is the source of available values,
    /// not a plugin grant: provider credentials admitted there must still
    /// be requested and granted by this plugin. Without that snapshot,
    /// available values come from this process.
    ///
    /// `env_pass` is composed through the same admission path as the
    /// baseline (`allowlisted_child_env_from`), not a raw name lookup: a
    /// manifest names a variable to request it, but the excluded
    /// privilege-bearing `ORBIT_*` names (`ORBIT_OPERATOR`,
    /// `ORBIT_WORKSPACE_CLAIM_TOKEN`) can never ride that request through
    /// even if present in the parent environment (`validate_structure`
    /// refuses them at the manifest too; this is the defense-in-depth
    /// boundary for a manifest loaded before that check existed).
    ///
    /// Materializes the program links first (`materialize_program_links`), so
    /// the `PATH` it names exists whenever it is returned. A diagnostic
    /// render uses [`Self::diagnostic_child_environment`] and does not write
    /// those links.
    pub fn child_environment(
        &self,
        ctx: &ToolContext,
        cwd: &str,
        tool_name: Option<&str>,
    ) -> Result<Vec<(String, String)>, OrbitError> {
        self.compose_child_environment(ctx, cwd, tool_name, ProgramLinks::Materialize)
    }

    /// The child environment a diagnostic render projects.
    ///
    /// Same variables as [`Self::child_environment`], including a `PATH` that
    /// names the program-link directory when this spec has a granted bare
    /// program. It does not create, repoint or remove the links in that
    /// directory, so rendering a same-namespace checkout leaves an installed
    /// backend's program links unchanged.
    pub fn diagnostic_child_environment(
        &self,
        ctx: &ToolContext,
        cwd: &str,
        tool_name: Option<&str>,
    ) -> Result<Vec<(String, String)>, OrbitError> {
        self.compose_child_environment(ctx, cwd, tool_name, ProgramLinks::Observe)
    }

    fn compose_child_environment(
        &self,
        ctx: &ToolContext,
        cwd: &str,
        tool_name: Option<&str>,
        program_links: ProgramLinks,
    ) -> Result<Vec<(String, String)>, OrbitError> {
        let env_pass = if self.granted(PluginGrant::EnvPass) {
            self.permissions.env_pass.as_slice()
        } else {
            &[]
        };
        let mut env_pairs = match ctx.proc_spawn_environment.as_deref() {
            Some(parent) => allowlisted_child_env_from(&ctx.env, parent, env_pass, &[]),
            None => allowlisted_child_env(&ctx.env, env_pass, &[]),
        };
        // Granted declared programs are discoverable by name whatever the
        // caller's `PATH`: prepend the host's program link directory, which
        // holds one link per still-granted name pointing at its recorded file.
        // A program whose recorded path is no longer granted gets no link, so
        // it adds nothing. The directory is not the recorded file's parent,
        // because a name reached through a symlink is not in that parent.
        // Observation names that directory without writing it: a rendered
        // validation must not change links a running backend already uses.
        let program_dir = match program_links {
            ProgramLinks::Materialize => self.materialize_program_links()?,
            ProgramLinks::Observe => self.granted_program_dir(),
        };
        let path_override = if let Some(program_dir) = program_dir {
            let mut path_dirs = vec![program_dir];
            if let Some(existing) = env_pair(&env_pairs, env_vars::PATH) {
                for dir in std::env::split_paths(existing) {
                    if !dir.as_os_str().is_empty() && !path_dirs.contains(&dir) {
                        path_dirs.push(dir);
                    }
                }
            }
            std::env::join_paths(&path_dirs)
                .ok()
                .map(|joined| joined.to_string_lossy().into_owned())
        } else {
            None
        };
        let mut set = |key: &str, value: String| upsert_env(&mut env_pairs, key, value);
        if let Some(path) = path_override {
            set(env_vars::PATH, path);
        }
        set("ORBIT_HOST_API", PLUGIN_HOST_API.to_string());
        // The plugin's folder must stay as it was granted, and an unconfined
        // Python backend would otherwise write its bytecode cache there.
        set(env_vars::PYTHONDONTWRITEBYTECODE, "1".to_string());
        set("ORBIT_VERSION", env!("CARGO_PKG_VERSION").to_string());
        set(env_vars::ORBIT_PLUGIN, self.provenance.name.clone());
        set("ORBIT_PLUGIN_VERSION", self.provenance.version.clone());
        set(
            "ORBIT_PLUGIN_ROOT",
            self.plugin_root.to_string_lossy().into_owned(),
        );
        set(
            "ORBIT_PLUGIN_STATE",
            self.state_dir.to_string_lossy().into_owned(),
        );
        if let Some(tool_name) = tool_name {
            set("ORBIT_TOOL_NAME", tool_name.to_string());
        }
        set("ORBIT_TOOL_CWD", cwd.to_string());
        if let Some(workspace_root) = ctx.workspace_root.as_ref() {
            set(
                "ORBIT_WORKSPACE_ROOT",
                workspace_root.to_string_lossy().into_owned(),
            );
        }
        // Always present, even when empty: information for the backend.
        // The callback gate does not read this value; identity is the session
        // record the child inherits on `PLUGIN_CALLBACK_FD`.
        set("ORBIT_ALLOWED_TOOLS", self.allowed_tools(ctx).join(","));
        // `requires.programs` is what a callback through `proc.spawn` may run.
        set(
            env_vars::ORBIT_PROC_ALLOWED_PROGRAMS,
            self.programs.join(","),
        );
        Ok(env_pairs)
    }

    /// `permissions.orbit_tools` ∩ the `orbit_tools` grant ∩ the caller's own
    /// allowlist when it has one (§4.2), minus anything a deny-mode caller's
    /// activity disallows — a callback never reaches past its caller.
    ///
    /// The intersection is taken per action: a manifest family the caller
    /// admits only partly contributes the `family:action` names it does admit,
    /// rather than all or nothing. Every consumer (the child's
    /// `ORBIT_ALLOWED_TOOLS`, the minted callback ceiling and the `mcp`
    /// session key) reads this one list.
    pub fn allowed_tools(&self, ctx: &ToolContext) -> Vec<String> {
        if !self.granted(PluginGrant::OrbitTools) {
            return Vec::new();
        }
        let run_binding_tools = ctx
            .run_binding
            .as_ref()
            .and_then(|binding| binding.tools.as_ref());
        orbit_types::workflow::narrow_tool_entries(&self.permissions.orbit_tools, |name| {
            // Entries are tools, families or `family:action` names; `name` is
            // a tool or one `family:action`.
            run_binding_tools.is_none_or(|tools| orbit_types::workflow::tool_allowed(name, tools))
                && (ctx.allowed_tools.is_empty()
                    || orbit_types::workflow::tool_allowed(name, &ctx.allowed_tools))
                && !ctx
                    .tool_deny_policy
                    .as_ref()
                    .is_some_and(|policy| policy.denies(name))
        })
    }
}

/// The text of a folder that filesystem rules are built from. Rules name paths
/// as text and read `*` and `?` as wildcards, so a folder that text cannot name
/// exactly, or whose own path holds a wildcard, is refused.
fn rule_folder(field: &str, what: &str, path: &Path) -> Result<String, PluginManifestError> {
    let refuse = |folder: &Path, reason: &str| {
        PluginManifestError::new(field, format!("{what} `{}` {reason}", folder.display()))
    };
    let physical = physical_with_missing_tail(path);
    for folder in [path, physical.as_path()] {
        if folder.to_str().is_none() {
            return Err(refuse(folder, "is not valid UTF-8"));
        }
    }
    if let Some(folder) = wildcard_spelling(path, &physical) {
        return Err(refuse(
            folder,
            "contains `*` or `?`, which filesystem rules read as wildcards; rename or move the \
             folder",
        ));
    }
    Ok(path.to_string_lossy().into_owned())
}

/// A manifest problem discovered while building the call-time sandbox
/// boundary — a template that cannot render, or a requested root that covers
/// a path a plugin may never write — is the host's security boundary
/// refusing the call, not malformed caller input.
pub(super) fn plugin_refusal(error: PluginManifestError) -> OrbitError {
    OrbitError::PolicyDenied(error.to_string())
}

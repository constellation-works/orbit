use super::{
    App, BTreeMap, Caller, Command, Core, DASHBOARD_PLUGIN_PAGE_ACTION, DashboardRow, LoadedPlugin,
    Operation, OrbitError, OsStr, Outcome, PanelRead, PathBuf, PluginGrantSet, PluginProvenance,
    ToolInvocationPort, Value, add_plugin, dashboard, disable_plugin, disable_plugin_in_workspace,
    enable_plugin, enable_plugin_in_workspace, ensure_plugin_state_visible, list_plugin_secrets,
    list_plugins, migrate_plugin_sidecars, page, plugin_doctor, remove_plugin,
    remove_plugin_secret, resolve_declared_programs, runtime, scaffold, set_plugin_secret,
    show_plugin, stale_plugin_callback_session_count, sync_plugins, test_plugin_dir,
    upgrade_plugin, validate_plugin_dir, validate_plugin_dir_for_workspace,
};

pub(super) struct PluginApp<'a>(std::marker::PhantomData<&'a ()>);

impl<'a> App for PluginApp<'a> {
    type Command = Command<'a>;

    type Outcome = Outcome;

    type Error = crate::Error;

    fn operation(command: &Self::Command) -> Operation {
        let (verb, target) = match command {
            Command::Add { source, .. } => ("add", Some(source.clone())),
            Command::Upgrade { name, .. } => ("upgrade", Some(name.clone())),
            Command::Enable { name, .. } => ("enable", Some(name.clone())),
            Command::Disable { name, .. } => ("disable", Some(name.clone())),
            Command::Remove { name, .. } => ("remove", Some(name.clone())),
            Command::List => ("list", None),
            Command::Show(name) => ("show", Some(name.clone())),
            Command::Doctor => ("doctor", None),
            Command::SetSecret { plugin, .. } => ("secret-set", Some(plugin.clone())),
            Command::ListSecrets(plugin) => ("secret-list", Some(plugin.clone())),
            Command::RemoveSecret { plugin, .. } => ("secret-rm", Some(plugin.clone())),
            Command::Validate { dir, .. } => ("validate", Some(dir.to_string_lossy().into_owned())),
            Command::Test { dir, .. } => ("test", Some(dir.to_string_lossy().into_owned())),
            Command::Scaffold { namespace, .. } => ("scaffold", Some(namespace.clone())),
            Command::Sync { .. } => ("sync", None),
            Command::Migrate(request) => ("migrate", Some(request.backend_command.clone())),
            Command::ReadPanel { namespace, .. } => ("panel", Some(namespace.clone())),
            Command::ReadPage { .. } => {
                return Operation::dashboard_read("plugin", "page");
            }
            Command::CallPage { namespace, .. } => ("page-call", Some(namespace.clone())),
            Command::CheckPageAction { .. } => {
                return Operation::dashboard_read("plugin", "page-action-check")
                    .requires(&DASHBOARD_PLUGIN_PAGE_ACTION);
            }
            Command::RunPageAction(run) => return run.operation(),
            Command::InvokeTool(call) => ("tool", Some(call.name.to_string())),
            Command::WorkspaceEnabled(_) => {
                return Operation::dashboard_read("plugin", "workspace-enabled");
            }
            Command::InstalledChanged => {
                return Operation::dashboard_read("plugin", "plugin-installed-changed");
            }
            Command::DashboardToggle(toggle) => return toggle.operation(),
        };
        Operation::command("plugin", verb)
            .target(Some("plugin"), target)
            .audit_role("admin")
    }

    fn run(core: &Core, command: Self::Command) -> Result<Outcome, crate::Error> {
        let outcome = match command {
            Command::Add { source, options } => {
                Outcome::Added(add_plugin(core.host()?, &source, &options)?)
            }
            Command::Upgrade {
                name,
                source,
                options,
            } => Outcome::Upgraded(upgrade_plugin(
                core.host()?,
                &name,
                source.as_deref(),
                &options,
            )?),
            Command::Enable {
                name,
                options,
                workspace,
            } => Outcome::Enabled(if workspace {
                if !options.grants.is_empty() {
                    return Err(OrbitError::InvalidInput(
                            "--grant is only valid with host scope; workspace scope never records grants"
                                .into(),
                        ));
                }
                if !options.follow.is_empty() {
                    return Err(OrbitError::InvalidInput(format!(
                        "--follow requires host scope. Use `orbit plugin enable {name} --follow <program>`."
                    )));
                }
                enable_plugin_in_workspace(core.host()?, &name, options.force)?
            } else {
                enable_plugin(core.host()?, &name, &options)?
            }),
            Command::Disable { name, workspace } => Outcome::Disabled(if workspace {
                disable_plugin_in_workspace(core.stored()?, &name)?
            } else {
                disable_plugin(core.host()?, &name)?
            }),
            Command::Remove {
                name,
                options,
                confirmed,
            } => {
                if !confirmed {
                    return Err(OrbitError::InvalidInput(format!(
                        "removing plugin '{name}' is irreversible; pass --confirm to proceed"
                    )));
                }
                let state_dir = core.base().global_root().join("state/plugins").join(&name);
                remove_plugin(core.host()?, &name, &options)?;
                Outcome::Removed(state_dir)
            }
            Command::List => Outcome::Listed(list_plugins(core.host()?)?),
            Command::Show(name) => Outcome::Shown {
                plugin: show_plugin(core.host()?, &name)?,
                state_visible: ensure_plugin_state_visible(core.base()).is_ok(),
            },
            Command::Doctor => {
                let results = plugin_doctor(core.host()?)?;
                let stale_callbacks = stale_plugin_callback_session_count(core.base())?;
                let issues = results
                    .iter()
                    .filter(|result| !result.intentional && !result.message.is_empty())
                    .count()
                    + usize::from(stale_callbacks > 0);
                Outcome::Diagnosed {
                    results,
                    stale_callbacks,
                    issues,
                }
            }
            Command::SetSecret {
                plugin,
                name,
                read,
                trailing_args,
            } => {
                if trailing_args {
                    return Err(OrbitError::InvalidInput(format!(
                        "a secret value is never taken from the command line, where other processes and \
                         shell history can read it; pipe it on stdin (`orbit plugin secret set {plugin} {name} < \
                         file`) or run the command in a terminal to be prompted"
                    )));
                }
                ensure_plugin_state_visible(core.base())?;
                Outcome::SecretSet(set_plugin_secret(core.stored()?, &plugin, &name, &read()?)?)
            }
            Command::ListSecrets(plugin) => {
                Outcome::SecretsListed(list_plugin_secrets(core.stored()?, &plugin)?)
            }
            Command::RemoveSecret { plugin, name } => {
                Outcome::SecretRemoved(remove_plugin_secret(core.base(), &plugin, &name)?)
            }
            Command::Validate {
                dir,
                first_party,
                render,
            } => Outcome::Validated(if render {
                validate_plugin_dir_for_workspace(
                    core.base(),
                    &dir,
                    first_party,
                    Some(&core.base().paths().repo_root),
                )
                        .map_err(|error| {
                            if core.base().shared_root() == core.base().global_root() {
                                OrbitError::InvalidInput(format!(
                                    "{error}; use --workspace <SELECTOR> if rendering needs workspace config"
                                ))
                            } else {
                                error
                            }
                        })?
            } else {
                validate_plugin_dir(core.base(), &dir, first_party)?
            }),
            Command::Test { dir, options } => {
                Outcome::Tested(test_plugin_dir(core.stored()?, &dir, &options)?)
            }
            Command::Scaffold {
                namespace,
                dir,
                force,
            } => Outcome::Scaffolded(scaffold::scaffold(&namespace, dir, force)?),
            Command::Sync { dry_run, grants } => {
                Outcome::Synced(sync_plugins(core.host()?, dry_run, &grants)?)
            }
            Command::Migrate(request) => {
                let (yaml, path) = migrate_plugin_sidecars(&request)?;
                Outcome::Migrated(yaml, path)
            }
            Command::ReadPanel { namespace, panel } => {
                Outcome::Panel(Box::new(PanelRead::new(core, namespace, panel)?))
            }
            Command::ReadPage { namespace, page } => {
                Outcome::Page(Box::new(page::resolve_page(core, &namespace, &page)?))
            }
            Command::CallPage {
                namespace,
                page,
                tool,
                input,
            } => Outcome::PageCall(Box::new(page::check_page_call(
                core, &namespace, &page, &tool, input,
            )?)),
            Command::CheckPageAction {
                namespace,
                page,
                tool,
                input,
            } => Outcome::PageAction(Box::new(page::check_page_action(
                core, &namespace, &page, &tool, input,
            )?)),
            Command::RunPageAction(run) => Outcome::ToolOutput(page::run_page_action(core, *run)?),
            Command::InvokeTool(call) => {
                if core.caller() != Caller::Tool {
                    return Err(OrbitError::PolicyDenied(
                        "plugin tools must use the tool entry".into(),
                    ));
                }
                Outcome::ToolOutput(core.run()?.run_tool_with_enforcement(
                    call.name,
                    call.input,
                    call.context,
                    call.enforcement,
                )?)
            }
            Command::WorkspaceEnabled(namespace) => Outcome::WorkspaceEnabled(
                crate::adapter::command::ensure_plugin_enabled_in_workspace(
                    core.host()?,
                    &namespace,
                )
                .is_ok(),
            ),
            Command::InstalledChanged => {
                Outcome::InstalledChanged(runtime::plugin_installed_changed(core.host()?)?)
            }
            Command::DashboardToggle(toggle) => {
                Outcome::DashboardToggled(dashboard::toggle(core, toggle)?)
            }
        };
        Ok(outcome)
    }

    fn dashboard_row(
        result: &Result<Outcome, crate::Error>,
        target: &str,
        arguments: Value,
    ) -> Option<DashboardRow> {
        Some(dashboard::row(result, target, arguments))
    }

    fn exit_code(outcome: &Outcome) -> i32 {
        match outcome {
            Outcome::Tested(report) => report.exit_code(),
            Outcome::Diagnosed { issues, .. } => i32::from(*issues > 0),
            _ => 0,
        }
    }
}

/// Describe the declared backend from a manifest, before any operator consent.
/// Unresolved declared programs are dropped as they are in both preview paths;
/// installed plugins instead use their recorded grants and program paths.
pub(super) fn manifest_preview_backend_inputs(
    plugin: &LoadedPlugin,
    search_path: Option<&OsStr>,
) -> (PluginProvenance, PluginGrantSet, BTreeMap<String, PathBuf>) {
    let grants = PluginGrantSet::from_grants(plugin.manifest.required_grants());
    let provenance = PluginProvenance {
        name: plugin.namespace().to_string(),
        version: plugin.manifest.metadata.version.clone(),
        manifest_digest: plugin.manifest_digest.clone(),
        grants: grants.to_recorded(),
    };
    let (program_paths, _) =
        resolve_declared_programs(&plugin.manifest.spec.requires.programs, search_path);
    (provenance, grants, program_paths)
}

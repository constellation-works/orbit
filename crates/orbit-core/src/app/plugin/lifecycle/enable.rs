//! `orbit plugin enable`: record grant consent and apply what the plugin
//! contributes.

use orbit_automation::auto_tasks::loader::AUTO_TASKS_DIR;
use orbit_automation::routines::loader::ROUTINES_DIR;
use orbit_common::OrbitError;
use orbit_engine::activity_job::{load_activity_catalog_asset, validate_catalog_activity_tools};
use orbit_tools::plugin::{
    LoadedPlugin, PluginProgramGrants, follow_step, load_plugin_dir, plugin_tree_digest,
    resolve_program_with_link,
};
use orbit_types::plugin::{escape_terminal_control, parse_stored_grants, resolve_grant_selection};
use std::collections::BTreeSet;
use std::path::Path;

use super::record::{installed_plugin, set_enabled, verified_install_path};
use crate::app::plugin::inspect::PluginSummary;
use crate::app::plugin::install;
use crate::app::plugin::secret::unset_secret_warnings;
use crate::app::plugin::seed::{PluginSeedOutcome, seed_plugin_definitions};
use crate::app::plugin::shipped_job_names;
use crate::app::plugin::skill::{PluginSkillLink, link_plugin_skills};
use crate::runtime::Host;
use crate::runtime::plugin::backend::plugin_backend;
use crate::runtime::plugin::content::PluginContentConsent;
use crate::runtime::plugin::definitions::load_plugin_definitions;
use crate::runtime::plugin::grants::{
    PageActionConsent, recorded_content, recorded_program_grants, witnessed_program_grants,
};

/// What `orbit plugin enable` was asked to do beyond recording grants.
#[derive(Debug, Clone, Default)]
pub struct PluginEnableOptions {
    /// Complete grant set to record when `--grant` is present. An empty list
    /// preserves the existing set for an ordinary re-enable; a lone `none`,
    /// `all` or `requested` selects by name instead of listing grants
    /// (see [`resolve_grant_selection`]).
    pub grants: Vec<String>,
    /// Declared bare names whose PATH symlinks the operator authorizes Orbit to follow.
    pub follow: Vec<String>,
    /// Overwrite a seeded definition the operator has since edited (§3).
    pub force: bool,
}

/// What a plugin contributes to the workspace once it is enabled.
#[derive(Debug, Clone, Default)]
pub(in crate::app::plugin) struct PluginContributions {
    pub(in crate::app::plugin) seeded: Vec<PluginSeedOutcome>,
    pub(in crate::app::plugin) skills: Vec<PluginSkillLink>,
    pub(in crate::app::plugin) warnings: Vec<String>,
}

/// Everything `orbit plugin enable` did, beyond flipping the record.
#[derive(Debug, Clone)]
pub struct PluginEnableResult {
    pub summary: PluginSummary,
    /// Routines and auto-tasks written (or deliberately preserved).
    pub seeded: Vec<PluginSeedOutcome>,
    /// Skill links maintained in the provider discovery roots.
    pub skills: Vec<PluginSkillLink>,
    /// Non-fatal problems an operator has to know about.
    pub warnings: Vec<String>,
}

/// Record the operator's grants, seed the plugin's schedules and link its
/// skills, then put its tools on the surface at the next runtime build.
///
/// The recorded grants are the only authority the loader consults (§4.1): a
/// tool whose plugin still lacks a required grant registers inactive with a
/// diagnostic naming it. Seeding writes each routine and auto-task once with
/// `enabled: false` and a provenance header, and never silently overwrites a
/// file the operator edited.
pub fn enable_plugin(
    runtime: &Host,
    name: &str,
    options: &PluginEnableOptions,
) -> Result<PluginEnableResult, OrbitError> {
    enable_plugin_checked(runtime, name, options, false)
}

/// Dashboard re-enable keeps the CLI's recorded consent exactly. The guard
/// runs before seeding or writing a row, and the path comparison uses the
/// same resolution later recorded by this invocation.
pub fn enable_plugin_from_dashboard(
    runtime: &Host,
    name: &str,
) -> Result<PluginEnableResult, OrbitError> {
    enable_plugin_checked(runtime, name, &PluginEnableOptions::default(), true)
}

fn enable_plugin_checked(
    runtime: &Host,
    name: &str,
    options: &PluginEnableOptions,
    preserve_consent: bool,
) -> Result<PluginEnableResult, OrbitError> {
    let _namespace_lock = install::lock_plugin_namespace(&runtime.base().global_root(), name)?;
    // Seeding reads definitions and skills out of the recorded tree, so the
    // row buys nothing until the path it names is this host's install.
    let installed = installed_plugin(runtime.stored(), name)?;
    let install_path = verified_install_path(runtime.base(), &installed)?;
    // Taken before anything is read from the folder: files that change while
    // this command runs then disagree with the digest, and stay refused.
    let files = plugin_tree_digest(&install_path)?;
    let recorded = recorded_content(&runtime.base().global_root(), name).unwrap_or_default();
    let changed_since = recorded
        .files
        .as_ref()
        .filter(|recorded| recorded.digest != files)
        .map(|recorded| recorded.digest.clone());
    if preserve_consent && let Some(previous) = &changed_since {
        return Err(OrbitError::PolicyDenied(format!(
            "plugin '{name}' has files that changed since they were granted: their digest was \
             {previous} and is now {files}; review them and run `orbit plugin enable {name}`"
        )));
    }
    if preserve_consent && recorded.files.as_ref().is_some_and(|files| !files.granted) {
        return Err(OrbitError::PolicyDenied(format!(
            "plugin '{name}' has files that have not been granted; review them and run `orbit plugin enable {name}`"
        )));
    }
    // `requested` needs the manifest, so it is resolved before the writes
    // below rather than deferred to `set_enabled`; an invalid `--grant` then
    // fails closed with nothing yet touched, as it always has.
    let plugin = load_plugin_dir(&install_path)?;
    // An empty `options.grants` is "no `--grant` flag": preserve the
    // recorded set (`None`). Anything else — including the explicit `none`
    // alias — is a complete replacement, even when it resolves to zero
    // grants (`Some(vec![])`).
    let record_grants: Option<Vec<String>> = if options.grants.is_empty() {
        None
    } else {
        let resolved = resolve_grant_selection(&options.grants, &plugin.manifest)?;
        Some(resolved.to_recorded())
    };
    let search_path = runtime.base().environment().search_path.as_deref();
    let witnessed = preserve_consent
        .then(|| witnessed_program_grants(&runtime.base().global_root(), &installed))
        .flatten();
    let (mut programs, program_warnings) = resolve_consented_programs(
        &runtime.base().global_root(),
        &plugin,
        search_path,
        &options.follow,
        witnessed.as_ref(),
    )?;
    if preserve_consent {
        let requested =
            resolve_grant_selection(&["requested".to_string()], &plugin.manifest)?.to_recorded();
        let requested_set: BTreeSet<_> = requested.iter().collect();
        let recorded_set: BTreeSet<_> = installed.grants.iter().collect();
        if witnessed.is_none() || requested_set != recorded_set {
            let flags = if requested.is_empty() {
                "--grant none".to_string()
            } else {
                requested
                    .iter()
                    .map(|grant| format!("--grant {grant}"))
                    .collect::<Vec<_>>()
                    .join(" ")
            };
            return Err(OrbitError::PolicyDenied(format!(
                "plugin '{name}' requests grants [{}], which differ from recorded consent or have no recorded witness; review with `orbit plugin enable {name} {flags}`",
                requested.join(", ")
            )));
        }
        if witnessed.as_ref() != Some(&programs)
            || (!plugin.manifest.spec.requires.programs.is_empty() && programs.programs.is_empty())
        {
            return Err(OrbitError::PolicyDenied(format!(
                "plugin '{name}' program paths differ from recorded consent (or none are recorded): requested {programs:?}, recorded {witnessed:?}; review with `orbit plugin enable {name}`"
            )));
        }
    }
    if !options.follow.is_empty() {
        let config = runtime.base().environment().config().resolve_layers(
            &orbit_config::ConfigRoots::new(
                runtime.base().global_root(),
                runtime.base().shared_root(),
            ),
        )?;
        let mut proposed = installed.clone();
        if let Some(grants) = &record_grants {
            proposed.grants.clone_from(grants);
        }
        let backend = plugin_backend(
            &runtime.base().global_root(),
            &proposed,
            &plugin,
            &config.plugins,
        );
        programs.programs = backend.spec().validate_followed_programs(
            runtime.base().environment().script_sandbox_environment(),
            Some(&runtime.base().paths().repo_root),
            &programs,
        )?;
    }
    // Only CLI enable can bind page-action consent to this load. A dashboard
    // re-enable carries forward the last recorded binding verbatim.
    let page_actions = (!preserve_consent).then(|| PageActionConsent::from_plugin(&plugin));
    // The dashboard carries the CLI's record unchanged.
    let content = if preserve_consent {
        recorded
    } else {
        PluginContentConsent::granting(files.clone(), &plugin, &programs)
    };
    let contributions = apply_enabled_contributions(runtime, &install_path, options.force)?;
    let warn_against: &[String] = record_grants.as_deref().unwrap_or_default();
    let mut warnings = unrequested_grant_warnings(&plugin, warn_against);
    if let Some(previous) = changed_since {
        warnings.push(format!(
            "plugin '{name}' has files that changed since they were last installed or granted; \
             this enable grants them as they are now (digest {files}, previously {previous})"
        ));
    }
    warnings.extend(contributions.warnings);
    // Every enable is consent, with or without `--grant`, so each one
    // resolves the declared programs afresh; re-running it is how an
    // operator records a program that moved or was installed since.
    warnings.extend(program_warnings);
    warnings.extend(unset_secret_warnings(
        &runtime.base().global_root(),
        &plugin,
    ));
    let summary = set_enabled(
        runtime,
        name,
        true,
        record_grants.as_deref(),
        Some(&programs),
        page_actions.as_ref(),
        Some(&content),
    )?;

    Ok(PluginEnableResult {
        summary,
        seeded: contributions.seeded,
        skills: contributions.skills,
        warnings,
    })
}

/// Resolve `plugin`'s `requires.programs` for an enabling command, against
/// this process's `PATH` — the consenting operator's — together with a
/// warning for every entry that did not resolve, and for every one that now
/// resolves somewhere other than the last consent recorded (design §4.3).
pub(in crate::app::plugin) fn resolve_consented_programs(
    global_root: &Path,
    plugin: &LoadedPlugin,
    search_path: Option<&std::ffi::OsStr>,
    follow: &[String],
    preserve: Option<&PluginProgramGrants>,
) -> Result<(PluginProgramGrants, Vec<String>), OrbitError> {
    let name = plugin.namespace();
    let declared = &plugin.manifest.spec.requires.programs;
    let follow_error = |program: &str, reason: &str| {
        let program = program.replace(['\r', '\n'], " ");
        let reason = reason.replace(['\r', '\n'], " ");
        OrbitError::InvalidInput(format!(
            "plugin '{name}' cannot follow program '{program}': {reason}; use --follow with a \
              declared bare name that resolves to an executable symlink on PATH"
        ))
    };
    for program in follow {
        if program.contains('/') || !declared.contains(program) {
            return Err(follow_error(
                program,
                "it is not a declared bare program name",
            ));
        }
    }
    let follow_names = follow;
    let previous = recorded_program_grants(global_root, name);
    let mut grants = PluginProgramGrants::default();
    let mut warnings = Vec::new();
    for program in declared {
        if let Some(approved) = preserve
            && let Some(link) = approved.followed_programs.get(program)
            && let Some(path) = approved.programs.get(program)
        {
            grants
                .followed_programs
                .insert(program.clone(), link.clone());
            grants.programs.insert(program.clone(), path.clone());
            continue;
        }
        let follow = follow.contains(program);
        let (path, link) = match resolve_program_with_link(program, search_path) {
            Ok(result) => result,
            Err(reason) if follow => return Err(follow_error(program, &reason)),
            Err(reason) => {
                warnings.push(format!(
                    "plugin '{name}' declares program `{program}`, which did not resolve: {reason}; its \
                      sandboxed backend cannot execute it. Make it resolve on PATH (or declare its \
                      absolute path), then re-run `orbit plugin enable {name}`"
                ));
                continue;
            }
        };
        if follow {
            let link =
                link.ok_or_else(|| follow_error(program, "the PATH entry is not a symbolic link"))?;
            grants.followed_programs.insert(program.clone(), link);
        } else if link.is_some() {
            let followed = declared
                .iter()
                .filter(|other| *other == program || follow_names.contains(other));
            warnings.push(format!(
                "plugin '{name}' pins the current target of `{}`; the grant stops working \
                  when a link update removes that target. To follow the link, {}",
                escape_terminal_control(program),
                follow_step(name, followed.map(String::as_str)),
            ));
        }
        if let Some(before) = previous
            .programs
            .get(program)
            .filter(|before| *before != &path)
        {
            warnings.push(format!(
                "plugin '{name}' program `{program}` now resolves to {} (previously {}); this \
                  enable records the new path",
                path.display(),
                before.display()
            ));
        }
        grants.programs.insert(program.clone(), path);
    }
    Ok((grants, warnings))
}

/// Seed the plugin's schedules and link its skills.
///
/// Applied at the moment the operator enables the plugin rather than at the
/// next runtime build: enabling is when they accepted what it contributes, and
/// a seeded file has to exist before the clock tick can see it. `orbit plugin
/// add --enable` runs the same path, so the two ways of enabling leave the
/// workspace in the same state.
pub(in crate::app::plugin) fn apply_enabled_contributions(
    runtime: &Host,
    install_path: &Path,
    force: bool,
) -> Result<PluginContributions, OrbitError> {
    let plugin = load_plugin_dir(install_path)?;
    let definitions =
        load_plugin_definitions(&plugin, &shipped_job_names()).map_err(|message| {
            OrbitError::InvalidInput(format!(
                "plugin '{}' is refused: {message}",
                plugin.namespace()
            ))
        })?;
    let seeded = seed_plugin_definitions(
        &plugin,
        &definitions,
        &runtime.base().shared_root().join(ROUTINES_DIR),
        &runtime.base().paths().local_dir.join(AUTO_TASKS_DIR),
        force,
    )?;
    let (skills, mut warnings) = link_plugin_skills(&runtime.base().global_root(), &plugin);
    warnings.extend(seeded.iter().filter_map(|outcome| outcome.warning.clone()));
    warnings.extend(unregistered_activity_tool_warnings(runtime, &plugin));
    Ok(PluginContributions {
        seeded,
        skills,
        warnings,
    })
}

pub(in crate::app::plugin) fn unrequested_grant_warnings(
    plugin: &orbit_tools::plugin::LoadedPlugin,
    grants: &[String],
) -> Vec<String> {
    let requested = plugin.manifest.required_grants();
    parse_stored_grants(grants)
        .unwrap_or_default()
        .iter()
        .filter(|entry| !requested.contains(&entry.grant))
        .map(|grant| {
            format!(
                "grant `{grant}` was supplied but plugin '{}' does not request it; it was recorded but grants no additional access",
                plugin.namespace()
            )
        })
        .collect()
}

/// A warning for every activity the plugin ships whose tool allowlist does
/// not validate against the tools this workspace registers, counting the
/// plugin's own tools, which register at the next runtime build. Such an
/// activity is withdrawn from the catalog: jobs that reference it are
/// refused, and every other job keeps running.
fn unregistered_activity_tool_warnings(runtime: &Host, plugin: &LoadedPlugin) -> Vec<String> {
    let first_party = plugin.manifest.claims_first_party_namespace();
    let mut registered = runtime.allowlist_known_tool_names();
    registered.extend(
        plugin
            .tools
            .iter()
            .map(|tool| plugin.tool_name(&tool.verb, first_party)),
    );
    let mut warnings = Vec::new();
    for path in &plugin.definitions.activities {
        // Unreadable or malformed files are refused by
        // `load_plugin_definitions` before this runs.
        let Ok(yaml) = std::fs::read_to_string(path) else {
            continue;
        };
        let Ok(Some(asset)) = load_activity_catalog_asset(path, &yaml, true) else {
            continue;
        };
        if let Err(error) = validate_catalog_activity_tools(
            &asset.name,
            &asset.spec,
            registered.iter().map(String::as_str),
        ) {
            warnings.push(format!(
                "plugin '{}': {error}; jobs that use activity `{}` are refused until the tool is \
                 registered in this workspace (install and enable the plugin that provides it)",
                plugin.namespace(),
                asset.name
            ));
        }
    }
    warnings
}

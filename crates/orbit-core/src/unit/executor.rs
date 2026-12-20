use orbit_common::OrbitError;
use orbit_store::{ExecutorDefDir, FileStore};
use orbit_types::identity::Crew;
use orbit_types::resource::{
    EXECUTOR_RESOURCE_SCHEMA_VERSION, ExecutorResource, ExecutorResourceSpec, ResourceKind,
};
use orbit_types::workflow::activity_job::{Provider, RETIRED_PROVIDER_IDS};
use orbit_types::workflow::{ExecutorDef, ExecutorImageInput, ExecutorSandboxKind, ExecutorType};

use crate::runtime::Stored;
use crate::unit::executor;

pub(crate) const DEFAULT_EXECUTOR_FILES: &[(&str, &str)] = &[
    ("claude", include_str!("../../assets/executors/claude.yaml")),
    ("codex", include_str!("../../assets/executors/codex.yaml")),
    ("gemini", include_str!("../../assets/executors/gemini.yaml")),
    (
        "antigravity",
        include_str!("../../assets/executors/antigravity.yaml"),
    ),
    ("grok", include_str!("../../assets/executors/grok.yaml")),
    (
        "copilot",
        include_str!("../../assets/executors/copilot.yaml"),
    ),
    ("muse", include_str!("../../assets/executors/muse.yaml")),
    (
        "local-shell",
        include_str!("../../assets/executors/local-shell.yaml"),
    ),
];

pub(crate) fn seed_default_executors(
    store: &FileStore<ExecutorDefDir>,
    overwrite: bool,
) -> Result<usize, OrbitError> {
    seed_default_executors_for_platform(store, overwrite, std::env::consts::OS)
}

/// Platform-injected core of [`seed_default_executors`]. The host OS is passed
/// explicitly (rather than read from `std::env::consts::OS`) so both the macOS
/// and Linux seeding paths can be exercised deterministically in tests on a
/// single CI host. See [ORB-10112].
pub(crate) fn seed_default_executors_for_platform(
    store: &FileStore<ExecutorDefDir>,
    overwrite: bool,
    target_os: &str,
) -> Result<usize, OrbitError> {
    store.write(|tx| seed_in(tx.executor_def(), overwrite, target_os))
}

fn seed_in(
    store: orbit_store::ExecutorDefRepository<'_, orbit_store::FileTx<'_, ExecutorDefDir>>,
    overwrite: bool,
    target_os: &str,
) -> Result<usize, OrbitError> {
    // Retire stale shipped executors for removed provider lanes (ORB-18096)
    // so an upgraded host does not keep listing them as available or broken.
    for retired in RETIRED_PROVIDER_IDS {
        store.delete(retired)?;
    }
    let mut created = 0usize;
    for (name, yaml) in DEFAULT_EXECUTOR_FILES {
        let def = parse_default_executor_for_platform(name, yaml, target_os)?;
        let existing = store.get(&def.name)?;
        match existing {
            None => {
                store.put(&def)?;
                created += 1;
            }
            Some(_) if overwrite => {
                store.put(&def)?;
                created += 1;
            }
            Some(existing) => {
                if let Some(migrated) =
                    migrated_default_executor_for_platform(&existing, &def, target_os)
                {
                    store.put(&migrated)?;
                    created += 1;
                }
            }
        }
    }
    Ok(created)
}

/// Select the sandbox setting a *shipped* executor should be installed with on
/// `target_os`. Shipped assets declare sandbox intent with the macOS backend;
/// Linux installs translate that marker to the native Bubblewrap backend.
///
/// On any other OS there is no backend, so the declared kind is kept rather
/// than dropped: dispatch then refuses the executor with the remedies instead
/// of spawning it bare. Windows runs Orbit inside WSL2, where the Linux build
/// and Bubblewrap apply unchanged.
///
/// This is deliberate platform selection for Orbit's own defaults, so it is
/// silent. It does NOT relax validation of user-authored executor defs: a
/// custom def that explicitly requests an incompatible sandbox backend is left
/// untouched here and still fails closed at dispatch in
/// `adapter::engine_host::actions::sandbox`. See [ORB-10112] / [ORB-10047].
fn select_shipped_sandbox(
    declared: Option<ExecutorSandboxKind>,
    target_os: &str,
) -> Option<ExecutorSandboxKind> {
    match declared {
        Some(kind) if !kind.is_available_on(target_os) && target_os == "linux" => {
            Some(ExecutorSandboxKind::LinuxBwrap)
        }
        other => other,
    }
}

pub(super) fn migrated_default_executor_for_platform(
    existing: &ExecutorDef,
    seeded: &ExecutorDef,
    target_os: &str,
) -> Option<ExecutorDef> {
    if existing.name != seeded.name {
        return None;
    }

    let mut migrated = existing.clone();
    let mut changed = false;

    if existing.executor_type == ExecutorType::AgentCli
        && seeded.executor_type == ExecutorType::DirectAgent
    {
        migrated.executor_type = ExecutorType::DirectAgent;
        changed = true;
    }

    // Re-align a platform-mismatched sandbox only when the shipped default
    // declares a replacement. A default without a sandbox (e.g. local-shell)
    // must keep an operator's setting so dispatch still fails closed rather
    // than silently removing confinement. See [ORB-14342].
    if let Some(kind) = existing.sandbox
        && let Some(seeded_kind) = seeded.sandbox
        && !kind.is_available_on(target_os)
        && kind != seeded_kind
    {
        tracing::debug!(
            executor = %existing.name,
            sandbox = %kind,
            target_os,
            "re-aligning platform-mismatched sandbox on installed default executor to seeded value",
        );
        migrated.sandbox = Some(seeded_kind);
        changed = true;
    }

    // Linux shipped without an OS wrapper before ORB-10552, and hosts without
    // a backend had the declared kind dropped, so an installed default
    // commonly has `None` rather than a mismatched concrete kind. Restore the
    // seeded kind on the next seed: Bubblewrap on Linux, and elsewhere the
    // declared kind so dispatch refuses instead of spawning bare. Explicit
    // `off` is a distinct, platform-independent choice and never enters here.
    if existing.sandbox.is_none()
        && seeded.sandbox.is_some_and(|kind| {
            (kind == ExecutorSandboxKind::LinuxBwrap && target_os == "linux")
                || !kind.is_available_on(target_os)
        })
    {
        migrated.sandbox = seeded.sandbox;
        changed = true;
    }

    // `host_os` is new. Copy the shipped declaration onto an installed default
    // that still omits it, and leave an operator-set value in place. An
    // executor that omits the field stays unrestricted.
    if existing.host_os.is_none() && seeded.host_os.is_some() {
        migrated.host_os.clone_from(&seeded.host_os);
        changed = true;
    }

    if changed { Some(migrated) } else { None }
}

pub(super) fn parse_default_executor_for_platform(
    name: &str,
    yaml: &str,
    target_os: &str,
) -> Result<ExecutorDef, OrbitError> {
    let resource: ExecutorResource = serde_yaml::from_str(yaml).map_err(|e| {
        OrbitError::InvalidInput(format!("invalid embedded executor def '{name}': {e}"))
    })?;
    if resource.schema_version != EXECUTOR_RESOURCE_SCHEMA_VERSION {
        return Err(OrbitError::InvalidInput(format!(
            "invalid embedded executor def '{name}': unsupported schemaVersion {}",
            resource.schema_version
        )));
    }
    if resource.kind != ResourceKind::Executor {
        return Err(OrbitError::InvalidInput(format!(
            "invalid embedded executor def '{name}': expected kind Executor, found {}",
            resource.kind
        )));
    }
    if resource.metadata.name != name {
        return Err(OrbitError::InvalidInput(format!(
            "default executor file key '{}' does not match metadata.name '{}'",
            name, resource.metadata.name
        )));
    }

    let mut def = resource.spec.into_executor_def(resource.metadata.name);

    // Shipped agent assets use their sandbox field as an opt-in marker. Keep
    // sandbox-exec on macOS, translate it to linux-bwrap on Linux, and keep
    // the declared kind on unsupported platforms so dispatch fails closed.
    // Custom definitions never pass through this selector, so their explicit
    // concrete choice remains fail-closed.
    def.sandbox = select_shipped_sandbox(def.sandbox, target_os);

    Ok(def)
}

/// The `inspection_args` the executor named `name` declares for a
/// pinned-source inspection run, or `None` when it declares none.
///
/// `installed` is the registered definition, if any. One that omits the
/// field (every definition installed before it existed, and the unregistered
/// fallback that runs the provider's own command) takes the declaration of
/// the shipped default with the same name, so an upgrade keeps the shipped
/// executors inspecting until an operator writes the field. The declaration
/// lives in the executor assets, never in code.
pub(crate) fn declared_inspection_args(
    installed: Option<&ExecutorDef>,
    name: &str,
) -> Option<Vec<String>> {
    if let Some(args) = installed.and_then(|def| def.inspection_args.as_ref()) {
        return Some(args.clone());
    }
    shipped_executor_spec(name).and_then(|spec| spec.inspection_args.clone())
}

/// Whether `crew` can run a pinned-source inspection activity: its
/// provider has a CLI runtime and its executor declares
/// `inspection_args`, the arguments that turn on its native file-read
/// and shell tools. Nothing here names a provider; the declaration lives
/// in executor configuration. A crew that cannot is passed over before
/// dispatch rather than launched to fail its observed-revision proof.
pub(crate) fn can_inspect(rt: &Stored, crew: &Crew) -> Result<bool, OrbitError> {
    let provider = crew.assignment.provider.as_str();
    if !Provider::parse(provider).is_ok_and(Provider::has_cli_runtime) {
        return Ok(false);
    }
    let installed = rt.get_executor_def(provider)?;
    Ok(executor::declared_inspection_args(installed.as_ref(), provider).is_some())
}

/// The `image_input` the executor named `name` declares, or `None` when it
/// cannot take images. Falls back to the shipped default of the same name
/// exactly as [`declared_inspection_args`] does, so an upgrade gives the
/// installed shipped executors the declarations their probes earned; a crew
/// opts out with `vision = false`.
pub(crate) fn declared_image_input(
    installed: Option<&ExecutorDef>,
    name: &str,
) -> Option<ExecutorImageInput> {
    if let Some(declared) = installed.and_then(|def| def.image_input.as_ref()) {
        return Some(declared.clone());
    }
    shipped_executor_spec(name).and_then(|spec| spec.image_input.clone())
}

/// The shipped executor named `name`, parsed once.
fn shipped_executor_spec(name: &str) -> Option<&'static ExecutorResourceSpec> {
    static SHIPPED: std::sync::OnceLock<
        std::collections::BTreeMap<&'static str, ExecutorResourceSpec>,
    > = std::sync::OnceLock::new();
    SHIPPED
        .get_or_init(|| {
            DEFAULT_EXECUTOR_FILES
                .iter()
                .filter_map(|(name, yaml)| {
                    serde_yaml::from_str::<ExecutorResource>(yaml)
                        .map_err(|error| {
                            tracing::warn!(executor = name, %error, "unreadable shipped executor");
                        })
                        .ok()
                        .map(|resource| (*name, resource.spec))
                })
                .collect()
        })
        .get(name)
}

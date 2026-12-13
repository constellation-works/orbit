//! Routine discovery [ORB-10021]: visit every registered, active owner
//! checkout on this host and load `.orbit/routines/*.yaml` from each —
//! fail-closed per file. An invalid definition becomes a load error and that
//! routine is treated as absent; it never fires with defaults. A definition
//! targeting a job in [`RETIRED_ROUTINE_JOBS`] is skipped as retired instead.

use orbit_common::protocol::yaml::parse_routine_yaml;
use orbit_types::workflow::RoutineDefinition;
use orbit_types::workflow::automation::members::StateTriggerKind;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::{fmt, fs};

use super::due::parse_cron;
use crate::condition::{ConditionCarrier, check_condition, check_guard};
use crate::definition_directory::{self, DefinitionDirectoryError, DefinitionEntryError};

/// Directory under a source workspace's `.orbit/` holding routine YAML files.
pub const ROUTINES_DIR: &str = "routines";

/// Subdirectory of [`ROUTINES_DIR`] that older checkouts used for definitions
/// that were not git-committed. `.orbit/` is now ignored in full, so this is
/// an ordinary subdirectory: files here still load for one release, then the
/// special-case scan will be dropped.
pub const LOCAL_ROUTINES_SUBDIR: &str = "local";

/// Job names a prior release shipped as routine targets that this release no
/// longer provides, each with why the work needs no routine any more.
///
/// A definition targeting one of these is loaded as *retired* rather than
/// failing to load: the file is dead weight until `orbit workspace sync`
/// retires it, not a broken definition worth an error on every clock tick.
/// A job of the same name that the source workspace still defines itself
/// resolves through the catalog first and is never treated as retired.
pub const RETIRED_ROUTINE_JOBS: &[(&str, &str)] = &[
    ("crew_memory_dream_pipeline", "crew memory was retired"),
    (
        "auto_task_scheduler_pipeline",
        "auto-task definitions are evaluated directly by every clock tick",
    ),
    (
        "task_triage_pipeline",
        "a failed run leaves its task blocked with the failure attached; re-backlogging is a \
         deliberate human transition",
    ),
    (
        "workspace_ship_pipeline",
        "scheduled shipping was removed; `orbit run auto` drains dispatch the backlog and \
         `orbit run ship` ships on demand",
    ),
    (
        "crew_performance_refresh_pipeline",
        "crew-performance weighting and the scorecard snapshot it refreshed were removed; \
         workflow.type_complexity_crews routes by type with no snapshot",
    ),
    (
        "evolution_pass_pipeline",
        "the weekly evolution pass and the evolution ledger were removed",
    ),
    (
        "ux_rules_pipeline",
        "the scheduled ux-rules filer was removed, so nothing runs UI rule checks on a schedule or \
         files tasks from them",
    ),
    (
        "finding_verification_pipeline",
        "finding verification was removed; a review-filed bug is approved and promoted like any \
         other task, and the task pilot still closes an invalid finding",
    ),
];

/// State-trigger kinds a prior release shipped routines on and this one
/// retired, each with its trigger token and why. The job they target
/// (`escalation_triage_pipeline`) still ships for the dashboard's manual
/// triage, so the trigger, not the job, is what retired.
const RETIRED_STATE_TRIGGERS: &[(StateTriggerKind, &str, &str)] = &[
    (
        StateTriggerKind::BlockEscalated,
        "block_escalated",
        "blocked-task triage is retired: final recovery is the single decider for a blocked \
         task and opens its decision request itself",
    ),
    (
        StateTriggerKind::PilotWarningsHeld,
        "pilot_warnings_held",
        "scheduled pilot-warning triage is retired; triage a held task from the dashboard's \
         Triage action, which still runs escalation_triage_pipeline",
    ),
];

/// A routine definition the catalog could not read or parse, or a routines
/// directory it could not list. A missing routines directory is not a problem:
/// that origin declares nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutineDefinitionProblem {
    /// File or directory the catalog could not use.
    pub path: PathBuf,
    /// Why that path did not yield a definition.
    pub message: String,
}

/// Parsed routine definitions plus the read, parse and listing failures that
/// stopped the catalog from seeing every file.
///
/// Unreadable and invalid files are omitted from [`Self::parsed`], so a name
/// collision check still treats them as claiming no name. Callers that decide
/// whether a preparation pilot is absent must read [`Self::problems`]: those
/// files are not absence.
#[derive(Debug, Clone)]
pub struct RoutineDefinitionScan {
    /// Definitions that parsed, workspace origin first, then local, each
    /// origin in path order.
    pub parsed: Vec<(PathBuf, RoutineDefinition)>,
    /// Read, parse and listing failures, in path order.
    pub problems: Vec<RoutineDefinitionProblem>,
}

struct ListedDefinitions {
    paths: Vec<PathBuf>,
    entry_problems: Vec<RoutineDefinitionProblem>,
}

/// Where a routine definition was found on disk. The directory decides; git
/// status is not consulted. Both locations are evaluated identically.
///
/// `Local` remains only so existing `.orbit/routines/local/` files keep
/// loading for one release. It is not a git-uncommitted origin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutineOrigin {
    /// A definition under `.orbit/routines/` (excluding `local/`).
    Workspace,
    /// A definition under `.orbit/routines/local/`. Accepted as a plain
    /// subdirectory for one release; not a distinct git origin.
    Local,
}

impl RoutineOrigin {
    /// Stable lowercase label for reporting (`workspace` / `local`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Local => "local",
        }
    }
}

/// One successfully loaded, fully validated routine.
#[derive(Debug, Clone)]
pub struct LoadedRoutine {
    /// The parsed definition.
    pub definition: RoutineDefinition,
    /// Directory the definition was loaded from (`workspace` or `local/`).
    pub origin: RoutineOrigin,
    /// Registry name of the source workspace.
    pub source_workspace: String,
    /// The source workspace's `.orbit` directory (dispatch root).
    pub source_orbit_dir: PathBuf,
    /// Path of the YAML file the definition came from.
    pub path: PathBuf,
}

/// A definition that parsed but targets a job in [`RETIRED_ROUTINE_JOBS`]:
/// skipped this pass, reported so `routine list` and the dashboard can show
/// it as retired rather than as a load error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetiredRoutine {
    /// The routine name the definition declares.
    pub name: String,
    /// Directory the definition was loaded from (`workspace` or `local/`).
    pub origin: RoutineOrigin,
    /// Registry name of the source workspace.
    pub source_workspace: String,
    /// Path of the YAML file the definition came from.
    pub path: PathBuf,
    /// The retired job the definition targets.
    pub job: String,
    /// Human-readable explanation, including the one step that clears the
    /// file. Discovery cannot tell a definition Orbit seeded from one the
    /// operator wrote, so it states the synchronization step and the layer
    /// owning managed-routine provenance narrows it — see
    /// [`retired_routine_reason`].
    pub reason: String,
    /// Retired state trigger, when this definition was retired because of its
    /// trigger kind. Skip rules and retired jobs leave this unset.
    pub retired_trigger: Option<StateTriggerKind>,
    /// Set when the caller's [`RoutineSkipRule`] parked the definition rather
    /// than its target job being retired. Core's only rule is a plugin that
    /// is not active where the file lives, which list surfaces hide unless
    /// asked.
    pub skipped: bool,
}

/// One fail-closed load failure, kept for reporting: the routine (or source)
/// it names is treated as absent this pass.
#[derive(Debug, Clone)]
pub struct RoutineLoadError {
    /// Registry name of the source workspace involved.
    pub source_workspace: String,
    /// File that failed, when the failure is file-scoped.
    pub path: Option<PathBuf>,
    /// Human-readable reason.
    pub message: String,
}

/// Result of resolving a routine target against the source workspace's job
/// catalog. A target can resolve from a healthy layer even when another layer
/// produced a load diagnostic that must still be reported.
#[derive(Debug, Clone, Default)]
pub struct RoutineCatalogLookup {
    /// Whether the requested job name resolves for execution.
    pub resolves: bool,
    /// A catalog diagnostic to report alongside a successfully resolved target.
    pub error: Option<String>,
}

/// Result of one discovery pass across all routine sources.
#[derive(Debug, Default)]
pub struct RoutineCollection {
    /// Valid routines, in stable (workspace, filename) order.
    pub routines: Vec<LoadedRoutine>,
    /// Definitions targeting a retired job, or parked by the caller's skip
    /// rule ([`RetiredRoutine::skipped`]), skipped without an error.
    pub retired: Vec<RetiredRoutine>,
    /// Routine/source load failures and catalog diagnostics reported during
    /// discovery.
    pub errors: Vec<RoutineLoadError>,
}

/// Explicit source description prepared by Core/registry composition.
#[derive(Debug, Clone)]
pub struct RoutineSource {
    pub workspace: String,
    pub orbit_dir: PathBuf,
}

/// Why a definition is skipped this pass without being an error.
///
/// The one caller is a definition a plugin seeded whose plugin is no longer
/// active: its target job left the catalog with the plugin, so evaluating it
/// would log the same load error on every clock tick. Reported as a skip so
/// `routine list` shows it, names the plugin, and stays quiet otherwise.
pub type RoutineSkipRule<'a> = dyn Fn(&Path, &RoutineDefinition) -> Option<String> + 'a;

#[derive(Debug)]
enum RoutinesDirectoryError {
    Missing,
    Invalid(String),
    List(std::io::Error),
}

impl fmt::Display for RoutinesDirectoryError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => formatter.write_str("routines directory is missing"),
            Self::Invalid(message) => formatter.write_str(message),
            Self::List(error) => write!(formatter, "{error}"),
        }
    }
}

/// A definition that parsed: either evaluable this pass, or retired.
enum RoutineLoad {
    Active(Box<LoadedRoutine>),
    Retired(RetiredRoutine),
}

struct RoutineLoadOutcome {
    routine: RoutineLoad,
    catalog_error: Option<String>,
}

/// Why a routine targeting `job` is retired, when that job is one a prior
/// release shipped and this one dropped.
pub fn retired_routine_job_reason(job: &str) -> Option<&'static str> {
    RETIRED_ROUTINE_JOBS
        .iter()
        .find(|(name, _)| *name == job)
        .map(|(_, reason)| *reason)
}

/// Compose a retired definition's reason: why the target is gone, then the
/// single step that clears the file. The advice is a parameter because only
/// the layer that owns the managed-routine templates can tell which step
/// applies — see [`sync_retirement_advice`] and [`manual_retirement_advice`].
pub fn retired_routine_reason(job: &str, retirement: &str, advice: &str) -> String {
    format!("target 'job:{job}' is retired in this Orbit ({retirement}); {advice}")
}

/// The step that clears a definition Orbit seeded: synchronization retires a
/// managed routine by content provenance.
pub fn sync_retirement_advice(workspace: &str) -> String {
    format!("run `orbit workspace sync` in workspace '{workspace}' to retire the definition")
}

/// The step that clears a definition Orbit did not write. Synchronization
/// never deletes an operator's own routine, so advertising it would leave the
/// operator running a command that reports `unchanged` forever [DANI-10502].
pub fn manual_retirement_advice(path: &Path) -> String {
    format!(
        "delete '{}' or retarget it at a job this Orbit ships",
        path.display()
    )
}

/// Whether `kind` is a retired state trigger.
pub fn is_retired_state_trigger(kind: StateTriggerKind) -> bool {
    RETIRED_STATE_TRIGGERS
        .iter()
        .any(|(retired, ..)| *retired == kind)
}

/// Compose the reason for a routine on a retired state trigger, then the
/// single step that clears the file.
pub fn retired_trigger_reason(kind: StateTriggerKind, advice: &str) -> String {
    let (_, token, why) = RETIRED_STATE_TRIGGERS
        .iter()
        .find(|(retired, ..)| *retired == kind)
        .copied()
        .unwrap_or((kind, "unknown", "this trigger is retired"));
    format!("trigger 'state:{token}' is retired in this Orbit ({why}); {advice}")
}

/// Load routines from every source workspace among `workspaces` (the same
/// runtimes are later used for dispatch), from both origins. Cross-origin
/// name collisions are load-time errors: every colliding definition is
/// dropped and each conflicting source is named.
pub fn collect_routines(
    workspaces: &[RoutineSource],
    catalog: &dyn Fn(&Path, &str) -> RoutineCatalogLookup,
) -> RoutineCollection {
    collect_routines_with_skips(workspaces, catalog, &|_, _| None)
}

/// [`collect_routines`] with a caller-supplied skip rule, checked before the
/// target is resolved so a skipped definition never produces a load error.
pub fn collect_routines_with_skips(
    workspaces: &[RoutineSource],
    catalog: &dyn Fn(&Path, &str) -> RoutineCatalogLookup,
    skip: &RoutineSkipRule<'_>,
) -> RoutineCollection {
    let mut collection = RoutineCollection::default();

    for source in workspaces {
        load_source_workspace(source, catalog, skip, &mut collection);
    }

    drop_name_collisions(&mut collection);
    collection
}

fn load_source_workspace(
    source: &RoutineSource,
    catalog: &dyn Fn(&Path, &str) -> RoutineCatalogLookup,
    skip: &RoutineSkipRule<'_>,
    collection: &mut RoutineCollection,
) {
    let mut catalog_errors = std::collections::BTreeSet::new();

    // Top-level YAML files. The `local/` subdirectory is a directory (never a
    // file) so it is skipped here and scanned separately for one release.
    match routine_definition_files(&source.orbit_dir, RoutineOrigin::Workspace) {
        Ok(listed) => {
            record_entry_problems(source, listed.entry_problems, collection);
            load_origin_files(
                listed.paths,
                RoutineOrigin::Workspace,
                source,
                catalog,
                skip,
                &mut catalog_errors,
                collection,
            );
        }
        // A source with no routines directory is simply an empty source.
        Err(RoutinesDirectoryError::Missing) => return,
        Err(error) => {
            collection.errors.push(RoutineLoadError {
                source_workspace: source.workspace.clone(),
                path: Some(source.orbit_dir.join(ROUTINES_DIR)),
                message: format!("failed to list routines directory: {error}"),
            });
            return;
        }
    }

    // `.orbit/routines/local/` remains loadable as a plain subdirectory.
    match routine_definition_files(&source.orbit_dir, RoutineOrigin::Local) {
        Ok(listed) => {
            let local_dir = source
                .orbit_dir
                .join(ROUTINES_DIR)
                .join(LOCAL_ROUTINES_SUBDIR);
            tracing::info!(
                workspace = %source.workspace,
                path = %local_dir.display(),
                ".orbit/routines/local/ is no longer a distinct origin; definitions there load as ordinary workspace routines and the subdirectory will be dropped as a special case in a later release"
            );
            record_entry_problems(source, listed.entry_problems, collection);
            load_origin_files(
                listed.paths,
                RoutineOrigin::Local,
                source,
                catalog,
                skip,
                &mut catalog_errors,
                collection,
            );
        }
        Err(RoutinesDirectoryError::Missing) => {}
        Err(error) => {
            collection.errors.push(RoutineLoadError {
                source_workspace: source.workspace.clone(),
                path: Some(
                    source
                        .orbit_dir
                        .join(ROUTINES_DIR)
                        .join(LOCAL_ROUTINES_SUBDIR),
                ),
                message: format!("failed to list routines directory: {error}"),
            });
        }
    }
}

/// Load every listed YAML file under `origin`. Only regular files are
/// considered, so a scan of `.orbit/routines/` never treats the `local/`
/// subdirectory as a definition.
fn load_origin_files(
    paths: Vec<PathBuf>,
    origin: RoutineOrigin,
    source: &RoutineSource,
    catalog: &dyn Fn(&Path, &str) -> RoutineCatalogLookup,
    skip: &RoutineSkipRule<'_>,
    catalog_errors: &mut std::collections::BTreeSet<String>,
    collection: &mut RoutineCollection,
) {
    for path in paths {
        match load_routine_file(&path, origin, source, catalog, skip) {
            Ok(RoutineLoadOutcome {
                routine,
                catalog_error,
            }) => {
                if let Some(error) = catalog_error {
                    let message = format!(
                        "failed to load job catalog for workspace '{}': {error}",
                        source.workspace
                    );
                    if catalog_errors.insert(message.clone()) {
                        collection.errors.push(RoutineLoadError {
                            source_workspace: source.workspace.clone(),
                            path: None,
                            message,
                        });
                    }
                }
                match routine {
                    RoutineLoad::Active(routine) => collection.routines.push(*routine),
                    RoutineLoad::Retired(routine) => collection.retired.push(routine),
                }
            }
            Err(message) => collection.errors.push(RoutineLoadError {
                source_workspace: source.workspace.clone(),
                path: Some(path),
                message,
            }),
        }
    }
}

fn map_directory_error(error: DefinitionDirectoryError) -> RoutinesDirectoryError {
    match error {
        DefinitionDirectoryError::Missing => RoutinesDirectoryError::Missing,
        DefinitionDirectoryError::Invalid(message) => RoutinesDirectoryError::Invalid(message),
    }
}

fn routine_definition_files(
    orbit_dir: &Path,
    origin: RoutineOrigin,
) -> Result<ListedDefinitions, RoutinesDirectoryError> {
    let root =
        definition_directory::canonical_definition_root(orbit_dir).map_err(map_directory_error)?;
    let routines = definition_directory::resolve_definition_child(&root, ROUTINES_DIR, "routines")
        .map_err(map_directory_error)?;
    let dir = match origin {
        RoutineOrigin::Workspace => routines,
        RoutineOrigin::Local => definition_directory::resolve_definition_child(
            &routines,
            LOCAL_ROUTINES_SUBDIR,
            "local routines",
        )
        .map_err(map_directory_error)?,
    };
    let (paths, errors) =
        definition_directory::list_definition_yaml(&dir).map_err(RoutinesDirectoryError::List)?;
    let entry_problems = errors
        .into_iter()
        .map(|error| entry_problem(&dir, error))
        .collect();
    Ok(ListedDefinitions {
        paths,
        entry_problems,
    })
}

fn entry_problem(dir: &Path, error: DefinitionEntryError) -> RoutineDefinitionProblem {
    match error {
        DefinitionEntryError::Read(error) => RoutineDefinitionProblem {
            path: dir.to_path_buf(),
            message: format!("failed to read a directory entry: {error}"),
        },
        DefinitionEntryError::Inspect(path, error) => RoutineDefinitionProblem {
            path,
            message: format!("failed to inspect: {error}"),
        },
    }
}

fn record_entry_problems(
    source: &RoutineSource,
    problems: Vec<RoutineDefinitionProblem>,
    collection: &mut RoutineCollection,
) {
    for problem in problems {
        collection.errors.push(RoutineLoadError {
            source_workspace: source.workspace.clone(),
            path: Some(problem.path),
            message: problem.message,
        });
    }
}

fn origin_directory(orbit_dir: &Path, origin: RoutineOrigin) -> PathBuf {
    let routines = orbit_dir.join(ROUTINES_DIR);
    match origin {
        RoutineOrigin::Workspace => routines,
        RoutineOrigin::Local => routines.join(LOCAL_ROUTINES_SUBDIR),
    }
}

/// Read and parse every routine definition under `orbit_dir`.
///
/// A missing routines directory adds nothing. A directory that cannot be
/// listed, and a file that cannot be read or parsed, are
/// [`RoutineDefinitionProblem`]s. Parsed definitions are still returned so a
/// caller can see the pilots it could load; the problems are what stop that
/// caller from treating the catalog as empty.
pub fn scan_routine_definitions(orbit_dir: &Path) -> RoutineDefinitionScan {
    let mut scan = RoutineDefinitionScan {
        parsed: Vec::new(),
        problems: Vec::new(),
    };
    scan_origin(orbit_dir, RoutineOrigin::Workspace, &mut scan);
    scan_origin(orbit_dir, RoutineOrigin::Local, &mut scan);
    scan.problems.sort_by(|left, right| {
        left.path
            .cmp(&right.path)
            .then_with(|| left.message.cmp(&right.message))
    });
    scan
}

fn scan_origin(orbit_dir: &Path, origin: RoutineOrigin, scan: &mut RoutineDefinitionScan) {
    let listed = match routine_definition_files(orbit_dir, origin) {
        Ok(listed) => listed,
        Err(RoutinesDirectoryError::Missing) => return,
        Err(error) => {
            scan.problems.push(RoutineDefinitionProblem {
                path: origin_directory(orbit_dir, origin),
                message: format!("failed to list routines: {error}"),
            });
            return;
        }
    };
    scan.problems.extend(listed.entry_problems);
    for path in listed.paths {
        match fs::read_to_string(&path) {
            Ok(raw) => match parse_routine_yaml(&raw) {
                Ok(definition) => scan.parsed.push((path, definition)),
                Err(error) => scan.problems.push(RoutineDefinitionProblem {
                    path,
                    message: format!("parse failed: {error}"),
                }),
            },
            Err(error) => scan.problems.push(RoutineDefinitionProblem {
                path,
                message: format!("read failed: {error}"),
            }),
        }
    }
}

/// Every routine name the workspace rooted at `orbit_dir` already claims,
/// across both origins, mapped to the file that declares it.
///
/// Names must be unique across every routine source on a host, so a caller
/// that is about to write new definitions uses this to detect a collision
/// before it becomes a load-time error that drops *both* definitions. Files
/// that fail to read or parse are skipped: [`collect_routines`] treats them
/// as absent, so they claim no name. That skip is not evidence the file is
/// absent. [`scan_routine_definitions`] reports it.
pub fn declared_routine_names(orbit_dir: &Path) -> BTreeMap<String, PathBuf> {
    let mut declared = BTreeMap::new();
    for (path, definition) in scan_routine_definitions(orbit_dir).parsed {
        declared.entry(definition.name).or_insert(path);
    }
    declared
}

/// The routine file in the workspace rooted at `orbit_dir` that declares
/// `name`, across both origins, with its definition or the reason it does not
/// load (shape, cron or condition checks; target resolution is not
/// consulted). A file that does not parse is matched by its stem. `None`
/// means no file declares the name.
pub fn find_routine_definition(
    orbit_dir: &Path,
    name: &str,
) -> Option<(PathBuf, Result<RoutineDefinition, String>)> {
    for origin in [RoutineOrigin::Workspace, RoutineOrigin::Local] {
        let Ok(listed) = routine_definition_files(orbit_dir, origin) else {
            continue;
        };
        for path in listed.paths {
            let parsed = fs::read_to_string(&path)
                .map_err(|error| format!("read failed: {error}"))
                .and_then(|raw| parse_routine_yaml(&raw).map_err(|error| error.to_string()));
            match parsed {
                Ok(definition) if definition.name == name => {
                    let checked = check_routine_definition(&definition).map(|()| definition);
                    return Some((path, checked));
                }
                Err(error) if path.file_stem().and_then(|stem| stem.to_str()) == Some(name) => {
                    return Some((path, Err(error)));
                }
                _ => {}
            }
        }
    }
    None
}

/// The checks a parsed definition passes before it loads: a cron trigger
/// parses, and a condition or `when:` guard type-checks against its schema.
fn check_routine_definition(definition: &RoutineDefinition) -> Result<(), String> {
    // Load-time cron validation: a routine with an unparsable trigger never
    // reaches the due computation.
    if definition.trigger.is_cron() {
        parse_cron(&definition.trigger.cron).map_err(|error| error.to_string())?;
    }
    // A condition is type-checked against its scope's schema; a refused
    // expression names its clause and position, and the routine is absent.
    if let Some(condition) = &definition.trigger.condition {
        check_condition(condition, ConditionCarrier::Routine).map_err(|error| error.to_string())?;
    }
    if let Some(when) = &definition.trigger.when {
        check_guard(when, "trigger.when", ConditionCarrier::Routine)
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn load_routine_file(
    path: &Path,
    origin: RoutineOrigin,
    source: &RoutineSource,
    catalog: &dyn Fn(&Path, &str) -> RoutineCatalogLookup,
    skip: &RoutineSkipRule<'_>,
) -> Result<RoutineLoadOutcome, String> {
    let raw = fs::read_to_string(path).map_err(|error| format!("read failed: {error}"))?;
    let definition = parse_routine_yaml(&raw).map_err(|error| error.to_string())?;

    // A caller-supplied skip wins over target resolution: the definition of a
    // plugin that is no longer active names a job that left with it, and the
    // honest report is "skipped because the plugin is gone", not "no such job".
    if let Some(reason) = skip(path, &definition) {
        return Ok(RoutineLoadOutcome {
            routine: RoutineLoad::Retired(RetiredRoutine {
                name: definition.name,
                origin,
                source_workspace: source.workspace.clone(),
                path: path.to_path_buf(),
                job: definition.target.job_name().to_string(),
                reason,
                retired_trigger: None,
                skipped: true,
            }),
            catalog_error: None,
        });
    }

    // A routine on a retired state trigger loads inert: the job it targets
    // still ships for manual triage, so it would otherwise run with a trigger
    // that observes nothing.
    if let Some(kind) = definition
        .trigger
        .state
        .as_ref()
        .map(|state| state.kind)
        .filter(|kind| is_retired_state_trigger(*kind))
    {
        return Ok(RoutineLoadOutcome {
            routine: RoutineLoad::Retired(RetiredRoutine {
                name: definition.name,
                origin,
                source_workspace: source.workspace.clone(),
                path: path.to_path_buf(),
                job: definition.target.job_name().to_string(),
                reason: retired_trigger_reason(kind, &sync_retirement_advice(&source.workspace)),
                retired_trigger: Some(kind),
                skipped: false,
            }),
            catalog_error: None,
        });
    }

    let job_name = definition.target.job_name();
    let catalog_lookup = catalog(&source.orbit_dir, job_name);
    // A routine whose target is a job a prior release shipped and this one
    // dropped is retired, not broken: it is skipped and reported as such so
    // the clock tick does not log the same load error forever. The catalog
    // wins when the workspace defines a job of that name itself.
    if !catalog_lookup.resolves
        && catalog_lookup.error.is_none()
        && let Some(reason) = retired_routine_job_reason(job_name)
    {
        return Ok(RoutineLoadOutcome {
            routine: RoutineLoad::Retired(RetiredRoutine {
                name: definition.name,
                origin,
                source_workspace: source.workspace.clone(),
                path: path.to_path_buf(),
                job: job_name.to_string(),
                reason: retired_routine_reason(
                    job_name,
                    reason,
                    &sync_retirement_advice(&source.workspace),
                ),
                retired_trigger: None,
                skipped: false,
            }),
            catalog_error: None,
        });
    }

    if !catalog_lookup.resolves {
        if let Some(error) = catalog_lookup.error {
            return Err(format!(
                "failed to load job catalog for workspace '{}': {error}",
                source.workspace
            ));
        }
        return Err(format!(
            "target 'job:{job_name}' does not resolve in workspace '{}': no such job in its catalog",
            source.workspace
        ));
    }

    // [ORB-12236] Definitions carry no host pin. A file that still has one
    // loads and is evaluated here; the warning names it so the key can be
    // dropped before the next release rejects it.
    if definition.has_legacy_host_pin() {
        tracing::warn!(
            target: "orbit.routines",
            path = %path.display(),
            routine = %definition.name,
            "routine still declares the retired `hosts:` key; it is ignored and the routine \
             is evaluated on this host — remove the key from the definition",
        );
    }

    check_routine_definition(&definition)?;

    Ok(RoutineLoadOutcome {
        routine: RoutineLoad::Active(Box::new(LoadedRoutine {
            definition,
            origin,
            source_workspace: source.workspace.clone(),
            source_orbit_dir: source.orbit_dir.clone(),
            path: path.to_path_buf(),
        })),
        catalog_error: catalog_lookup.error,
    })
}

/// Names must be unique across every routine source on a host; a collision is
/// a load-time error and every colliding definition is treated as absent
/// (fail-closed — firing an arbitrary winner would make behavior depend on
/// iteration order). Each colliding definition's error names all conflicting
/// sources.
fn drop_name_collisions(collection: &mut RoutineCollection) {
    // Collect a stable, sorted descriptor of every source per name.
    let mut sources_by_name: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for routine in &collection.routines {
        sources_by_name
            .entry(routine.definition.name.clone())
            .or_default()
            .push(format!(
                "{} ({} origin, workspace '{}')",
                routine.path.display(),
                routine.origin.as_str(),
                routine.source_workspace
            ));
    }
    let colliding: BTreeMap<String, Vec<String>> = sources_by_name
        .into_iter()
        .filter_map(|(name, mut sources)| {
            if sources.len() > 1 {
                sources.sort();
                Some((name, sources))
            } else {
                None
            }
        })
        .collect();
    if colliding.is_empty() {
        return;
    }
    let mut kept = Vec::with_capacity(collection.routines.len());
    for routine in collection.routines.drain(..) {
        if let Some(sources) = colliding.get(&routine.definition.name) {
            collection.errors.push(RoutineLoadError {
                source_workspace: routine.source_workspace.clone(),
                path: Some(routine.path.clone()),
                message: format!(
                    "routine name '{}' is defined by more than one source; names must be \
                     unique across every workspace's `workspace` and `local` origins on a \
                     host — defined at: {}",
                    routine.definition.name,
                    sources.join("; ")
                ),
            });
        } else {
            kept.push(routine);
        }
    }
    collection.routines = kept;
}

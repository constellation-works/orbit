//! Authoritative task/source inputs for the shared material fingerprint.

use orbit_automation::members::preparation::{self, MaterialEvidence};
use orbit_automation::routines::loader::{
    ROUTINES_DIR, RoutineDefinitionProblem, declared_routine_names, scan_routine_definitions,
};
use orbit_automation::{AutomationError, DeferredReason};
use orbit_common::OrbitError;
use orbit_common::fs::selector::Selector;
use orbit_common::protocol::yaml::parse_routine_yaml;
use orbit_store::RegisteredTaskResolution;
use orbit_store::contract::JobRunQuery;
use orbit_types::task::{NO_DRAIN_TAG, Task, TaskPilotState, TaskStatus};
use orbit_types::workflow::JobRunState;
use orbit_types::workflow::automation::members::{
    MaterialField, MemberAttempt, PreparationEligibility, PreparationPolicy, SourceSensitivity,
    StateTrigger, StateTriggerKind,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::app::automation::source::{
    BudgetClock, LISTING_LIMIT, OUTPUT_LIMIT, SOURCE_DEADLINE, Source,
};
use crate::app::run::read_run_state;
use crate::app::run::show_job_run;
use crate::app::task;
use crate::app::task::ESCALATION_TRIAGE_JOB;
use crate::app::task::PilotFingerprints;
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::unit::managed_asset::{
    ConfinedAssetPath, MANAGED_ASSET_MANIFEST_FILE, ManagedAssetLayout,
    load_managed_asset_manifest, resolve_confined_asset_path,
};

/// Repository instructions captured from one immutable source revision.
///
/// The serialized form deliberately remains the fingerprint input used before
/// this cache existed, so sharing it changes work performed, not evidence.
#[derive(Clone)]
pub(crate) struct InstructionSnapshot(String);

/// Per-path selector object cache. A pinned revision is immutable, so the
/// object a path names there never changes; sharing it across the tasks and
/// fingerprints of one apply removes one tree lookup per shared selector
/// without changing evidence. Only successes are cached; failures recompute.
/// Bounded to the most recent 512 entries to avoid unbounded growth in a
/// long-lived process.
type SelectorObjectCache = std::collections::HashMap<(String, String), Option<String>>;

pub(super) struct PreparationRoutine {
    pub(super) name: String,
    pub(super) path: PathBuf,
    pub(super) enabled: bool,
    pub(super) owned_here: bool,
    is_task_pilot: bool,
    eligibility: PreparationEligibility,
    wait: chrono::Duration,
}

/// The preparation routines this checkout declares, captured for one
/// admission pass. Ownership limits which routines can make a task wait.
pub(crate) struct FootprintPilots {
    pub(super) routines: Vec<PreparationRoutine>,
    /// Read, parse and listing failures. Non-empty means the catalog cannot
    /// prove the pilot is off.
    catalog_problems: Vec<RoutineDefinitionProblem>,
}

impl FootprintPilots {
    /// Read preparation routines from both definition origins.
    ///
    /// A definition that does not read or parse prepares nothing. It is also
    /// not absence: [`Self::state`] stays enabled so the pilot-off waiver is
    /// not granted, and [`Self::catalog_problems`] names the failure.
    pub(crate) fn load(runtime: &Stored) -> Self {
        let identity = runtime.automation_machine_identity();
        let scan = scan_routine_definitions(&runtime.base().shared_root());
        let mut seen = BTreeSet::new();
        let routines = scan
            .parsed
            .into_iter()
            .filter_map(|(path, definition)| {
                // The first file to claim a name wins, matching
                // `declared_routine_names`. A later duplicate is not a second
                // pilot.
                if !seen.insert(definition.name.clone()) {
                    return None;
                }
                let trigger = definition.trigger.state?;
                (trigger.kind == StateTriggerKind::PreparationEligible).then(|| {
                    let wait = trigger
                        .max_wait_minutes
                        .saturating_add(trigger.deadline_minutes);
                    let is_task_pilot = is_task_pilot_routine_path(&path);
                    PreparationRoutine {
                        name: definition.name,
                        path,
                        enabled: definition.enabled,
                        owned_here: identity == Some(trigger.owner_machine.as_str()),
                        is_task_pilot,
                        eligibility: trigger.eligibility,
                        wait: chrono::Duration::minutes(i64::from(wait)),
                    }
                })
            })
            .collect();
        let catalog_problems = scan.problems;
        if !catalog_problems.is_empty() {
            tracing::warn!(
                count = catalog_problems.len(),
                "preparation catalog could not be loaded; readiness guards stay in place"
            );
        }
        Self {
            routines,
            catalog_problems,
        }
    }

    /// Read, parse and listing failures from the catalog this pass loaded.
    pub(crate) fn catalog_problems(&self) -> &[RoutineDefinitionProblem] {
        &self.catalog_problems
    }

    /// The workspace setting admission uses for the pilot-off waiver.
    ///
    /// `Off` only when every routine definition was read and parsed and none
    /// is an enabled preparation routine. A catalog that could not be read
    /// or parsed is not off: the state stays `Enabled` so the footprint and
    /// complexity guards remain. Pauses, ownership and eligibility do not
    /// change this.
    pub(crate) fn state(&self) -> TaskPilotState {
        if !self.catalog_problems.is_empty() || self.routines.iter().any(|routine| routine.enabled)
        {
            TaskPilotState::Enabled
        } else {
            TaskPilotState::Off
        }
    }

    /// Until when `task` waits for a pilot to prepare it, or `None` when no
    /// pilot here would.
    pub(crate) fn prepares_until(&self, task: &Task) -> Option<chrono::DateTime<chrono::Utc>> {
        self.routines
            .iter()
            .filter(|routine| routine.enabled && routine.owned_here)
            .filter(|routine| {
                routine_pilot_exclusion(task, routine.is_task_pilot, &routine.eligibility).is_none()
            })
            .map(|routine| task.updated_at + routine.wait)
            .max()
    }
}

/// Whether `path` is the workspace's seeded `task_pilot` routine file
/// (`.orbit/routines/task_pilot.yaml`, directly under `routines/`). The
/// loader also reads `.yml`, but the managed seed is only ever the exact
/// `.yaml` file, so a `task_pilot.yml` definition is a custom routine.
pub(crate) fn is_task_pilot_routine_path(path: &Path) -> bool {
    path.parent()
        .and_then(Path::file_name)
        .is_some_and(|dir| dir == ROUTINES_DIR)
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name == "task_pilot.yaml")
}

/// Whether `routine` in `base` is the workspace's seeded `task_pilot` routine,
/// identified by its seeded `.orbit/routines/task_pilot.yaml` file or its
/// recorded `routineProvenance.task_pilot` manifest entry.
pub(crate) fn is_task_pilot_routine(base: &Base, routine: &str) -> bool {
    let shared_root = base.shared_root();
    if let Some(path) = declared_routine_names(&shared_root).get(routine) {
        return is_task_pilot_routine_path(path);
    }
    let routines_dir = shared_root.join(ROUTINES_DIR);
    let manifest_path = routines_dir.join(MANAGED_ASSET_MANIFEST_FILE);
    matches!(
        resolve_confined_asset_path(&routines_dir, Path::new(MANAGED_ASSET_MANIFEST_FILE)),
        Ok(ConfinedAssetPath::File(_))
    ) && load_managed_asset_manifest(&manifest_path, "routine", ManagedAssetLayout::YamlStem)
        .ok()
        .flatten()
        .and_then(|manifest| manifest.routine_provenance.get("task_pilot").cloned())
        .is_some_and(|provenance| provenance.binding.name == routine)
}

/// Scheduled preparation must leave approved manual-only work free to start.
/// This filter sits outside freshness so it does not invalidate pilot evidence.
pub(crate) fn routine_pilot_exclusion(
    task: &Task,
    task_pilot_routine: bool,
    eligibility: &PreparationEligibility,
) -> Option<String> {
    if task::pilot::skips_pilot(&task.tags) {
        return Some("excluded_tag: no-pilot".into());
    }
    if task_pilot_routine && let Some(tag) = task::pilot::no_diff_tag(&task.tags) {
        return Some(format!("excluded_tag: {tag}"));
    }
    if !preparation::eligible(task, eligibility) {
        return Some(
            eligibility
                .exclude_tags
                .iter()
                .find(|tag| task.tags.contains(tag))
                .map_or_else(
                    || "task_ineligible".to_string(),
                    |tag| format!("excluded_tag: {tag}"),
                ),
        );
    }
    (task.status == TaskStatus::Backlog && task.tags.iter().any(|tag| tag == NO_DRAIN_TAG))
        .then(|| format!("excluded_tag: {NO_DRAIN_TAG}"))
}

/// Last-revision instruction cache. A pinned revision is immutable, so the
/// same revision string names the same tree in any checkout that contains it;
/// sharing the snapshot across the tasks of one apply (and across sequential
/// applies at the same revision) removes one full tree walk per fingerprint
/// without changing evidence. Only successes are cached; failures recompute.
fn instructions_cache() -> &'static std::sync::Mutex<Option<(String, InstructionSnapshot)>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<Option<(String, InstructionSnapshot)>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(None))
}

fn selector_cache() -> &'static std::sync::Mutex<SelectorObjectCache> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<SelectorObjectCache>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(SelectorObjectCache::new()))
}

fn selector_cached(revision: &str, path: &str) -> Option<Option<String>> {
    selector_cache()
        .lock()
        .ok()?
        .get(&(revision.to_string(), path.to_string()))
        .cloned()
}

fn selector_store(revision: &str, path: &str, object: Option<String>) {
    if let Ok(mut cache) = selector_cache().lock() {
        if cache.len() >= 512 {
            // Evict an arbitrary entry; the next lookup recomputes it.
            if let Some(key) = cache.keys().next().cloned() {
                cache.remove(&key);
            }
        }
        cache.insert((revision.to_string(), path.to_string()), object);
    }
}

/// The policy a `preparation_eligible` consumer evaluates: its trigger's
/// eligibility, and its freshness resolved routine > `config.toml` > built-in
/// default per key [ORB-12745, ORB-13638]. A run with no trigger evaluates
/// the default eligibility under the configured freshness.
pub(crate) fn resolve_policy(runtime: &Base, trigger: Option<&StateTrigger>) -> PreparationPolicy {
    let configured = runtime.task_pilot_freshness();
    match trigger {
        Some(trigger) => PreparationPolicy {
            eligibility: trigger.eligibility.clone(),
            freshness: configured.overridden_by(&trigger.freshness),
        },
        None => PreparationPolicy {
            eligibility: PreparationEligibility::default(),
            freshness: configured.normalized(),
        },
    }
}

/// The policy the state consumer `consumer` evaluates, from the
/// `trigger.state` of the routine its key names in this workspace's routine
/// catalog. Every consumer of an assessment — scheduling, the prepare/apply
/// fingerprint check and promotion — resolves it this way so one definition
/// governs all of them.
///
/// A consumer whose routine no longer exists, or is no longer a state
/// routine, resolves as if it had no trigger. That is fail-closed: a
/// fingerprint computed under the wrong policy never matches an accepted
/// assessment, so stale evidence is withheld rather than trusted.
pub(crate) fn consumer_policy(
    runtime: &Base,
    consumer: &str,
) -> Result<PreparationPolicy, OrbitError> {
    let Some((_, name)) = consumer.rsplit_once("/routine/") else {
        return Ok(resolve_policy(runtime, None));
    };
    let Some(path) = declared_routine_names(&runtime.shared_root()).remove(name) else {
        return Ok(resolve_policy(runtime, None));
    };
    let raw = std::fs::read_to_string(&path)
        .map_err(|error| OrbitError::Io(format!("read routine '{}': {error}", path.display())))?;
    let definition = parse_routine_yaml(&raw)?;
    Ok(resolve_policy(runtime, definition.trigger.state.as_ref()))
}

/// The policy a task-pilot run evaluates: its state claim's consumer policy,
/// or the unrouted one for an explicit or manual run that carries no claim.
pub(crate) fn claim_policy(
    runtime: &Base,
    claim: Option<&MemberAttempt>,
) -> Result<PreparationPolicy, OrbitError> {
    claim
        .map(|claim| consumer_policy(runtime, &claim.consumer))
        .unwrap_or_else(|| Ok(resolve_policy(runtime, None)))
}

pub(crate) fn fingerprint(
    runtime: &Host,
    task: &Task,
    revision: &str,
    policy: &PreparationPolicy,
) -> Result<String, AutomationError> {
    fingerprint_with_instructions(
        runtime,
        task,
        revision,
        &|revision| instructions(runtime.base(), revision),
        policy,
    )
}

/// Task-pilot can assess a local workspace without a Git source snapshot.
/// Keep its no-target freshness check on the same material contract while
/// recording explicitly that no immutable source or instructions were pinned.
pub(crate) fn pilot_fingerprint(
    runtime: &Host,
    task: &Task,
    revision: Option<&str>,
    policy: &PreparationPolicy,
) -> Result<String, AutomationError> {
    if let Some(revision) = revision {
        return fingerprint(runtime, task, revision, policy);
    }
    let evidence = evidence(
        runtime,
        task,
        None,
        &|_| Ok(InstructionSnapshot("[]".into())),
        policy,
    )?;
    preparation::fingerprint(task, &evidence, policy)
}

pub(crate) fn instructions(
    runtime: &Base,
    revision: &str,
) -> Result<InstructionSnapshot, AutomationError> {
    if let Ok(cached) = instructions_cache().lock()
        && let Some((cached_revision, snapshot)) = cached.as_ref()
        && cached_revision == revision
    {
        return Ok(snapshot.clone());
    }
    let root = &runtime.paths().repo_root;
    // libgit2 reads the pinned tree without a child process per file. A
    // partial clone (whose missing blobs only Git fetches lazily from its
    // promisor remote) or a repository libgit2 cannot open (such as reftable
    // refs) keeps the bounded Git commands. Modern Git records partial clones
    // via `remote.<name>.promisor = true` without `extensions.partialclone`,
    // which libgit2 opens and then fails on missing blobs. The bare-key
    // spelling (`promisor` with no value) is the same boolean true.
    let instructions = match git2::Repository::open(root) {
        Ok(repo) if !is_partial_clone(&repo) => instructions_in_process(
            &repo,
            revision,
            runtime.environment().delivery_environment(),
        )?,
        _ => instructions_with_git(
            &Source::new(root, runtime.environment().delivery_environment()),
            revision,
        )?,
    };

    let snapshot = InstructionSnapshot(
        serde_json::to_string(&instructions)
            .map_err(|error| AutomationError::Evidence(error.to_string()))?,
    );
    if let Ok(mut cached) = instructions_cache().lock() {
        *cached = Some((revision.to_string(), snapshot.clone()));
    }
    Ok(snapshot)
}

fn is_partial_clone(repo: &git2::Repository) -> bool {
    let Ok(config) = repo.config() else {
        return false;
    };
    if config
        .get_string("extensions.partialclone")
        .is_ok_and(|value| !value.is_empty())
    {
        return true;
    }
    let Ok(mut entries) = config.entries(None) else {
        return false;
    };
    while let Some(entry) = entries.next() {
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(name) = entry.name() else {
            continue;
        };
        // A valueless entry is Git's shorthand for boolean true, and
        // `ConfigEntry::value` panics when no value is defined, so it must
        // not be called before `has_value` is checked.
        if name.starts_with("remote.")
            && name.ends_with(".promisor")
            && (!entry.has_value() || entry.value().and_then(git2::Config::parse_bool) == Ok(true))
        {
            return true;
        }
    }
    false
}

/// The instruction files at `revision`, in `git ls-tree -r` order (byte
/// order of the full path), under the same budgets and failure reasons as
/// [`instructions_with_git`], so the snapshot and its fingerprint are
/// identical whichever reader produced them.
fn instructions_in_process(
    repo: &git2::Repository,
    revision: &str,
    env: &orbit_common::Env,
) -> Result<Vec<(String, String)>, AutomationError> {
    let tree = repo
        .revparse_single(revision)
        .and_then(|object| object.peel_to_tree())
        .map_err(local_git_error)?;
    let started = BudgetClock::start(env);
    let mut paths = Vec::new();
    let mut failure = None;
    let mut listed_bytes = 0u64;
    let walked = tree.walk(git2::TreeWalkMode::PreOrder, |root, entry| {
        if started.elapsed() >= SOURCE_DEADLINE {
            failure = Some(AutomationError::Deferred(DeferredReason::SourceDeadline));
            return git2::TreeWalkResult::Abort;
        }
        let Ok(name) = entry.name() else {
            failure = Some(AutomationError::Evidence(
                "Git instruction path is not UTF-8".into(),
            ));
            return git2::TreeWalkResult::Abort;
        };
        if entry.kind() == Some(git2::ObjectType::Tree) {
            return git2::TreeWalkResult::Ok;
        }
        // `ls-tree -r -z --name-only` lists each non-tree path and a NUL.
        listed_bytes += (root.len() + name.len() + 1) as u64;
        if listed_bytes > LISTING_LIMIT {
            failure = Some(AutomationError::Deferred(DeferredReason::SourceBudget));
            return git2::TreeWalkResult::Abort;
        }
        if matches!(name, "AGENTS.md" | "CLAUDE.md") {
            paths.push((format!("{root}{name}"), entry.id()));
        }
        git2::TreeWalkResult::Ok
    });
    if let Some(error) = failure {
        return Err(error);
    }
    walked.map_err(local_git_error)?;
    paths.sort_by(|left, right| left.0.cmp(&right.0));
    let mut instructions = Vec::new();
    for (path, oid) in paths {
        if instructions.len() >= 50 {
            return Err(AutomationError::Deferred(
                DeferredReason::InstructionScanBudget,
            ));
        }
        let blob = repo.find_blob(oid).map_err(local_git_error)?;
        // `git show` output above one command's evidence cap defers.
        if blob.size() as u64 > OUTPUT_LIMIT {
            return Err(AutomationError::Deferred(DeferredReason::SourceBudget));
        }
        let content = std::str::from_utf8(blob.content())
            .map_err(|_| AutomationError::Deferred(DeferredReason::SourceInvalidUtf8))?;
        instructions.push((path, content.to_owned()));
    }
    Ok(instructions)
}

fn instructions_with_git(
    source: &Source<'_>,
    revision: &str,
) -> Result<Vec<(String, String)>, AutomationError> {
    // `git ls-tree` matches pathspecs literally and rejects glob magic, so
    // `**/AGENTS.md` lists nothing. Stream the pinned tree and keep
    // instruction basenames: the full listing of a large repository passes
    // the cap on one command's output, so it is filtered, not buffered. `-z`
    // keeps a path that contains spaces or quotes intact. Dirty worktree
    // files are not in that tree, so they cannot certify it.
    let paths = source.git_matching_paths(
        &[
            "ls-tree",
            "-r",
            "-z",
            "--name-only",
            "--full-tree",
            revision,
        ],
        |path| matches!(path.rsplit('/').next(), Some("AGENTS.md" | "CLAUDE.md")),
    )?;

    let mut instructions = Vec::new();

    for path in &paths {
        if instructions.len() >= 50 {
            return Err(AutomationError::Deferred(
                DeferredReason::InstructionScanBudget,
            ));
        }
        instructions.push((
            path.to_string(),
            source.git_preserving_output(&["show", &format!("{revision}:{path}")])?,
        ));
    }
    Ok(instructions)
}

/// Reads instructions through `instructions` — so a caller can share one
/// snapshot per revision — and only when the policy makes them material.
pub(crate) fn fingerprint_with_instructions(
    runtime: &Host,
    task: &Task,
    revision: &str,
    instructions: &dyn Fn(&str) -> Result<InstructionSnapshot, AutomationError>,
    policy: &PreparationPolicy,
) -> Result<String, AutomationError> {
    let evidence = evidence(runtime, task, Some(revision), instructions, policy)?;
    preparation::fingerprint(task, &evidence, policy)
}

pub(crate) fn fingerprints(
    runtime: &Host,
    task: &Task,
    revision: &str,
    policy: &PreparationPolicy,
) -> Result<PilotFingerprints, AutomationError> {
    let evidence = read_evidence(runtime, task, revision, policy)?;
    Ok(PilotFingerprints {
        material: preparation::fingerprint(task, &evidence, policy)?,
        status_neutral: preparation::fingerprint_ignoring_status(task, &evidence, policy)?,
        components: preparation::component_digests(task, &evidence, policy)?,
    })
}

/// Re-read the freshness components at refusal time. Apply uses this only
/// when the status-neutral retry cannot absorb a material drift.
pub(crate) fn component_digests(
    runtime: &Host,
    task: &Task,
    revision: &str,
    policy: &PreparationPolicy,
) -> Result<BTreeMap<String, String>, AutomationError> {
    let evidence = read_evidence(runtime, task, revision, policy)?;
    preparation::component_digests(task, &evidence, policy)
}

fn read_evidence(
    runtime: &Host,
    task: &Task,
    revision: &str,
    policy: &PreparationPolicy,
) -> Result<MaterialEvidence, AutomationError> {
    evidence(
        runtime,
        task,
        Some(revision),
        &|revision| instructions(runtime.base(), revision),
        policy,
    )
}

/// Read only the evidence `policy` makes material: an unread input can
/// neither invalidate an assessment nor cost a git or registry lookup.
fn evidence(
    runtime: &Host,
    task: &Task,
    revision: Option<&str>,
    instructions: &dyn Fn(&str) -> Result<InstructionSnapshot, AutomationError>,
    policy: &PreparationPolicy,
) -> Result<MaterialEvidence, AutomationError> {
    let freshness = &policy.freshness;
    let mut evidence = MaterialEvidence {
        pilot_feasibility_rules: Some(task::pilot::feasibility_rules_digest()),
        ..MaterialEvidence::default()
    };
    if freshness.includes(MaterialField::Dependencies) {
        evidence.dependencies = Value::Array(dependency_evidence(runtime.stored(), task)?);
    }
    if freshness.includes(MaterialField::Crew) {
        evidence.assignment = assignment_evidence(runtime, task)?;
    }
    if freshness.includes(MaterialField::Instructions) {
        let snapshot = match revision {
            Some(revision) => instructions(revision)?,
            None => InstructionSnapshot("[]".into()),
        };
        evidence.instructions = json!(snapshot.0);
    }
    evidence.source = match (freshness.source_sensitivity, revision) {
        (SourceSensitivity::Ignore, _) => Value::Null,
        (_, None) => json!("no_git_source"),
        (SourceSensitivity::Any, Some(revision)) => json!(revision),
        (SourceSensitivity::ContextFiles, Some(revision)) => {
            selector_objects(runtime.base(), revision, &task.context_files)?
        }
    };
    Ok(evidence)
}

/// The git object id each selector path names at `revision`, `null` where the
/// path does not exist there [ORB-13638]. A directory's tree id changes with
/// anything beneath it, so the head going stale for a selector is exactly a
/// commit touching a path under it (`file:`/`dir:` by prefix, `symbol:`
/// through its file). Module and command selectors name no repository path.
fn selector_objects(
    runtime: &Base,
    revision: &str,
    selectors: &[String],
) -> Result<Value, AutomationError> {
    let mut paths = BTreeSet::new();
    let mut root_selected = false;
    for selector in selectors {
        let Ok(parsed) = selector.parse::<Selector>() else {
            continue;
        };
        let path = match parsed {
            Selector::Dir { path } if path == "." => {
                root_selected = true;
                continue;
            }
            Selector::Dir { path } | Selector::File { path } | Selector::Symbol { path, .. } => {
                path
            }
            _ => continue,
        };
        if !path.is_empty()
            && path != "."
            && !path.starts_with('/')
            && !path.starts_with("../")
            && path != ".."
        {
            paths.insert(path);
        }
    }
    // As for instructions, a repository libgit2 cannot open uses Git.
    let root = &runtime.paths().repo_root;
    let repo = git2::Repository::open(root).ok();
    if root_selected {
        // The root tree covers every narrower selector, including paths added
        // after the assessment. Git does not list `.` as an ls-tree path.
        // The tree id is immutable for the revision, so it is cached.
        if let Some(cached) = selector_cached(revision, ".")
            && let Some(tree) = cached
        {
            return Ok(json!({".": tree}));
        }
        let tree = match &repo {
            Some(repo) => revision_tree(repo, revision)?.id().to_string(),
            None => Source::new(root, runtime.environment().delivery_environment()).git(&[
                "rev-parse",
                "--verify",
                "--end-of-options",
                &format!("{revision}^{{tree}}"),
            ])?,
        };
        selector_store(revision, ".", Some(tree.clone()));
        return Ok(json!({".": tree}));
    }
    if paths.len() > 50 {
        return Err(AutomationError::Deferred(
            DeferredReason::SelectorScanBudget,
        ));
    }
    // A path under another selected directory is already covered by that
    // directory's tree id; listing both would make git expand the directory.
    let covered = |path: &String| {
        paths
            .iter()
            .any(|other| other != path && path.starts_with(&format!("{other}/")))
    };
    let mut objects = paths
        .iter()
        .filter(|path| !covered(path))
        .map(|path| (path.clone(), Value::Null))
        .collect::<BTreeMap<_, _>>();
    if objects.is_empty() {
        return Ok(json!(objects));
    }
    let Some(repo) = repo else {
        // Fill what the per-revision cache already holds; only uncached paths
        // pay for a Git lookup, and each result populates the cache.
        let mut uncached: Vec<String> = Vec::new();
        for (path, slot) in objects.iter_mut() {
            if let Some(cached) = selector_cached(revision, path) {
                if let Some(object) = cached {
                    *slot = json!(object);
                }
            } else {
                uncached.push(path.clone());
            }
        }
        if !uncached.is_empty() {
            let mut args = vec![
                "--literal-pathspecs",
                "ls-tree",
                "-z",
                "--full-tree",
                revision,
                "--",
            ];
            args.extend(uncached.iter().map(String::as_str));
            let listing =
                Source::new(root, runtime.environment().delivery_environment()).git(&args)?;
            let mut found = std::collections::BTreeSet::new();
            for entry in listing.split('\0') {
                let Some((meta, path)) = entry.split_once('\t') else {
                    continue;
                };
                if let (Some(slot), Some(object)) = (objects.get_mut(path), meta.split(' ').nth(2))
                {
                    *slot = json!(object);
                    selector_store(revision, path, Some(object.to_string()));
                    found.insert(path.to_string());
                }
            }
            for path in uncached {
                if !found.contains(&path) {
                    selector_store(revision, &path, None);
                }
            }
        }
        return Ok(json!(objects));
    };
    // Selector paths are normalized (no `.`, empty or trailing components),
    // so an exact tree lookup names what the literal ls-tree pathspec lists.
    // Immutable per revision, so shared across tasks and fingerprints.
    let mut uncached = Vec::new();
    for (path, slot) in objects.iter_mut() {
        if let Some(cached) = selector_cached(revision, path) {
            if let Some(object) = cached {
                *slot = json!(object);
            }
        } else {
            uncached.push(path.clone());
        }
    }
    if !uncached.is_empty() {
        let tree = revision_tree(&repo, revision)?;
        for path in uncached {
            let object = match tree.get_path(Path::new(&path)) {
                Ok(entry) => Some(entry.id().to_string()),
                Err(error) if error.code() == git2::ErrorCode::NotFound => None,
                Err(error) => return Err(local_git_error(error)),
            };
            selector_store(revision, &path, object.clone());
            if let Some(slot) = objects.get_mut(&path)
                && let Some(object) = object
            {
                *slot = json!(object);
            }
        }
    }
    Ok(json!(objects))
}

fn revision_tree<'r>(
    repo: &'r git2::Repository,
    revision: &str,
) -> Result<git2::Tree<'r>, AutomationError> {
    repo.revparse_single(revision)
        .and_then(|object| object.peel_to_tree())
        .map_err(local_git_error)
}

fn local_git_error(error: git2::Error) -> AutomationError {
    AutomationError::Deferred(DeferredReason::EvidenceUnavailable(format!(
        "local Git material: {error}"
    )))
}

fn dependency_evidence(runtime: &Stored, task: &Task) -> Result<Vec<Value>, AutomationError> {
    let mut dependencies = Vec::new();
    let mut resolved = Vec::new();

    for id in task.dependencies().iter().take(51) {
        if dependencies.len() + resolved.len() == 50 {
            return Err(AutomationError::Deferred(
                DeferredReason::DependencyScanBudget,
            ));
        }
        match task::resolve_dependency_task(runtime, id)? {
            RegisteredTaskResolution::Resolved(dependency) => resolved.push(dependency),
            // Another host's authority. This machine cannot read the body and
            // must not invent one, so the reference is recorded as explicitly
            // unverified rather than resolved or dropped. That matches the
            // readiness contract, which treats a reference it cannot verify
            // here as not blocking rather than as satisfied
            // (`TaskReferenceIndex::is_not_verifiable_here`); preparation
            // never upgrades it to a status.
            RegisteredTaskResolution::ForeignAuthority => {
                dependencies.push(json!({"id": id, "resolution": "not_verifiable_here"}));
            }
            // A prefix this machine does own, with nothing bound to it: the
            // prerequisite is gone, not elsewhere. Fail closed and name it.
            RegisteredTaskResolution::Missing => {
                let reason = format!(
                    "task '{task_id}' depends on '{id}', which no workspace registered on this machine owns; restore that task, or remove the dependency, before preparing '{task_id}'",
                    task_id = task.id
                );
                return Err(OrbitError::InvalidInput(reason).into());
            }
        }
    }

    // Report status under the rule readiness and dispatch apply, so a
    // dependency archived after it reached `done` reads as `done` here too.
    let mut status_by_id = resolved
        .iter()
        .map(|dependency| (dependency.id.clone(), dependency.status))
        .collect::<BTreeMap<_, _>>();
    task::satisfy_completed_archived_dependencies(runtime, &mut status_by_id, [task]);
    // The serialized shape of a resolved dependency is unchanged, so following
    // ownership changes which prerequisites can be read, not the fingerprint
    // of any task that already prepared.
    for dependency in resolved {
        let status = status_by_id
            .get(&dependency.id)
            .copied()
            .unwrap_or(dependency.status);
        dependencies.push(json!({"id": dependency.id, "status": status,
            "relations": dependency.relations, "criteria": dependency.acceptance_criteria,
            "description": dependency.description, "plan": dependency.plan,
            "refs": dependency.external_refs, "pr_status": dependency.pr_status}));
    }

    dependencies.sort_by_key(|value| value["id"].as_str().unwrap_or_default().to_string());
    Ok(dependencies)
}

/// The crew a task would actually run under. Looked up, not dispatch-checked:
/// enabling or disabling the crew does not change what the task would be
/// prepared against, and dispatch refuses a disabled crew on its own.
fn assignment_evidence(runtime: &Host, task: &Task) -> Result<Value, AutomationError> {
    let assignment = runtime.lookup_crew_for_task(None, task.crew.as_deref())?;
    Ok(json!({"effective_assignment": {"crew": assignment.name,
        "model": assignment.assignment.model, "provider": assignment.assignment.provider}}))
}

/// Tasks held by active pilot runs: by their prepare reservations and their
/// successful preparation checkpoints. Reconcile stale owners before treating
/// their checkpoints as holds; a terminal run no longer prevents another pilot
/// from preparing its tasks.
pub(crate) fn active_task_pilot_preparations(
    runtime: &Run,
) -> Result<BTreeMap<String, BTreeSet<String>>, OrbitError> {
    let mut prepared_by_task = active_preparations(runtime, "task_pilot_pipeline")?;
    // A run holds its tasks from its reservation in prepare, before its
    // checkpoint persists.
    for (task_id, run_ids) in super::pilot_reservation::live_reservations(runtime)? {
        prepared_by_task.entry(task_id).or_default().extend(run_ids);
    }
    Ok(prepared_by_task)
}

pub(crate) fn active_escalation_triages(
    runtime: &Run,
) -> Result<BTreeMap<String, BTreeSet<String>>, OrbitError> {
    active_preparations(runtime, ESCALATION_TRIAGE_JOB)
}

/// The prepared checkpoint of each live escalation triage run that holds
/// `task_id`, by run id.
pub(crate) fn escalation_triage_checkpoints_holding(
    runtime: &Run,
    task_id: &str,
) -> Result<BTreeMap<String, Value>, OrbitError> {
    let mut holding = BTreeMap::new();
    for_each_active_preparation(
        runtime,
        ESCALATION_TRIAGE_JOB,
        |run_id, output, task_ids| {
            if task_ids.iter().any(|id| id == task_id) {
                holding.insert(run_id.to_string(), output.clone());
            }
        },
    )?;
    Ok(holding)
}

/// The tasks each live run of `job_id` holds by a successful preparation
/// checkpoint, keyed by task.
fn active_preparations(
    runtime: &Run,
    job_id: &str,
) -> Result<BTreeMap<String, BTreeSet<String>>, OrbitError> {
    let mut prepared_by_task = BTreeMap::<String, BTreeSet<String>>::new();
    for_each_active_preparation(runtime, job_id, |run_id, _, task_ids| {
        for task_id in task_ids {
            prepared_by_task
                .entry(task_id)
                .or_default()
                .insert(run_id.to_string());
        }
    })?;
    Ok(prepared_by_task)
}

/// Visit each live run of `job_id` that holds tasks by a successful
/// preparation checkpoint, with that checkpoint and the tasks it holds.
fn for_each_active_preparation(
    runtime: &Run,
    job_id: &str,
    mut visit: impl FnMut(&str, &Value, Vec<String>),
) -> Result<(), OrbitError> {
    let workspace_root = runtime.base().paths().repo_root.canonicalize()?;
    for state in [
        JobRunState::Pending,
        JobRunState::Running,
        JobRunState::Retrying,
    ] {
        let runs = runtime
            .stored()
            .stores()
            .jobs()
            .list_job_runs_filtered(&JobRunQuery {
                job_id: Some(job_id.to_string()),
                state: Some(state),
                terminal_only: false,
                created_since: None,
                limit: None,
                ..Default::default()
            })?;
        for run in runs {
            let run = show_job_run(runtime, &run.run_id)?;
            if run.state.is_terminal() {
                continue;
            }
            let Some(state) = read_run_state(runtime.stored(), &run.run_id)? else {
                continue;
            };
            let Some((output, task_ids)) =
                state.step_outputs.iter().find_map(|(step_index, output)| {
                    (state.step_states.get(step_index) == Some(&JobRunState::Success))
                        .then(|| prepared_task_ids(output, &workspace_root))
                        .flatten()
                        .map(|task_ids| (output, task_ids))
                })
            else {
                continue;
            };
            visit(&run.run_id, output, task_ids);
        }
    }
    Ok(())
}

fn prepared_task_ids(output: &Value, workspace_root: &Path) -> Option<Vec<String>> {
    let object = output.as_object()?;
    let prepared_workspace = object.get("workspace_path")?.as_str()?;
    if Path::new(prepared_workspace) != workspace_root
        || !object.get("partitions")?.is_array()
        || !object.get("tasks")?.is_array()
        || !matches!(object.get("mode")?.as_str(), Some("automatic" | "explicit"))
    {
        return None;
    }
    object
        .get("task_ids")?
        .as_array()?
        .iter()
        .map(|task_id| task_id.as_str().map(ToOwned::to_owned))
        .collect()
}

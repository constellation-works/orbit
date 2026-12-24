//! Which job delivers a shipped task, and which jobs hold a task's delivery
//! slot (design `docs/design/plugins/2_design.md` §4.5).
//!
//! A job opts in with `spec.task_delivery`. A task opts in with one
//! `delivery:<job>` tag. Without the tag a shipped task goes through
//! `task_<mode>_pipeline`, unchanged; with it, the named job must be active and
//! deliver the ship mode, or shipping refuses. Nothing here falls back. The
//! one cross-mode selection is `delivery:task_local_pipeline` in a PR ship:
//! local delivery needs nothing from a forge, so a task may always choose it.
//!
//! The PR pipeline opens its pull request through a forge, so admission
//! refuses that route when no Git remote of the checkout names a network host
//! ([`PrForgeCheck`]) — before any run, worktree or crew exists.

use orbit_common::OrbitError;
use orbit_common::fs::git::run_git;
use orbit_types::task::{DELIVERY_JOB_TAG_PREFIX, Task, delivery_job_selection};
use orbit_types::workflow::{
    self, ActivityV2Spec, JobKind, JobV2, JobV2Step, JobV2StepBody, ShipMode,
};
use orbit_types::workspace::{git_remote_network_host, redact_git_remote};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};

use crate::app::run::load_v2_job_asset_by_name;
use crate::app::run::load_v2_job_assets;
use crate::app::run::resolved_job_spec;
use crate::app::run::{DEFAULT_JOB_FILES, is_default_job_name, shipped_job_spec};
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::stored::locks::parse_task_ids;

const MAX_CACHED_FORGE_REMOTES: usize = 16;

static FORGE_REMOTE_CACHE: std::sync::Mutex<std::collections::VecDeque<CachedForgeRemote>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());

struct CachedForgeRemote {
    repo_root: std::path::PathBuf,
    stamp: GitRemoteConfigStamp,
    result: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConfigFileStamp {
    path: std::path::PathBuf,
    meta: Option<ConfigFileMeta>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ConfigFileMeta {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct GitRemoteConfigStamp {
    dot_git: ConfigFileMeta,
    files: Vec<ConfigFileStamp>,
}

impl GitRemoteConfigStamp {
    fn capture(repo_root: &std::path::Path, env: &orbit_common::EnvSnapshot) -> Option<Self> {
        for name in [
            "GIT_CONFIG",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_NOSYSTEM",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_PARAMETERS",
            "GIT_DIR",
            "GIT_COMMON_DIR",
            "GIT_WORK_TREE",
        ] {
            if env.var(name).is_some() {
                return None;
            }
        }
        let dot_git_path = repo_root.join(".git");
        let dot_git = config_file_meta(&dot_git_path).ok()??;
        let (git_dir, common_dir) = resolve_git_dirs(&dot_git_path)?;
        let mut paths = vec![common_dir.join("config")];
        if git_dir != common_dir {
            paths.push(git_dir.join("config.worktree"));
        }
        paths.push(std::path::PathBuf::from("/etc/gitconfig"));
        let home = std::path::PathBuf::from(env.var("HOME")?);
        paths.push(home.join(".gitconfig"));
        if let Some(xdg) = env.var("XDG_CONFIG_HOME").filter(|value| !value.is_empty()) {
            paths.push(std::path::PathBuf::from(xdg).join("git/config"));
        } else {
            paths.push(home.join(".config/git/config"));
        }
        let mut files = Vec::with_capacity(paths.len());
        for path in paths {
            let meta = config_file_meta(&path).ok()?;
            files.push(ConfigFileStamp { path, meta });
        }
        Some(Self { dot_git, files })
    }

    fn has_no_includes(&self) -> bool {
        self.files.iter().all(|entry| {
            if entry.meta.is_none() {
                return true;
            }
            let Ok(bytes) = std::fs::read(&entry.path) else {
                return false;
            };
            !contains_ascii_case_insensitive(&bytes, b"include")
        })
    }
}

/// The job a gate dispatches for one bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DeliveryRoute {
    pub(crate) job_name: String,
    /// A `delivery:<job>` tag chose the job; `false` is the default pipeline.
    pub(crate) selected: bool,
    /// The plugin contributing the selected job, when it is a plugin job.
    pub(crate) plugin: Option<String>,
}

impl DeliveryRoute {
    /// The route opens a pull request, so it needs a forge remote.
    pub(crate) fn opens_pull_request(&self) -> bool {
        self.job_name == workflow::TASK_PR_PIPELINE_JOB
    }

    /// The route merges into the local base without a pull request.
    pub(crate) fn delivers_locally(&self) -> bool {
        self.job_name == workflow::TASK_LOCAL_PIPELINE_JOB
    }
}

/// One admission pass's view of whether `pr_open` could find a forge. The
/// checkout's remotes are read at most once, and only if a route needs them.
#[derive(Default)]
pub(crate) struct PrForgeCheck(OnceCell<Option<String>>);

impl PrForgeCheck {
    /// Refuse with [`OrbitError::PrForgeRemoteMissing`] when no remote of the
    /// checkout names a network host. Remotes that cannot be read are not
    /// evidence of a missing forge: delivery then reports what it finds.
    pub(crate) fn require(&self, runtime: &Base) -> Result<(), OrbitError> {
        match self.0.get_or_init(|| missing_forge_remote(runtime)) {
            Some(remotes) => Err(OrbitError::PrForgeRemoteMissing {
                remotes: remotes.clone(),
            }),
            None => Ok(()),
        }
    }
}

/// The refusal PR delivery from this checkout would meet at admission, or
/// `None` when a remote names a network host (or the remotes cannot be
/// read). Doctor reports the same verdict admission enforces.
pub fn pr_forge_refusal(rt: &Base) -> Option<OrbitError> {
    PrForgeCheck::default().require(rt).err()
}

/// Resolve the route for `tasks` and refuse a PR route `forge` finds no
/// forge remote for.
pub(crate) fn resolve_admitted_delivery_route(
    rt: &Host,
    tasks: &[Task],
    mode: ShipMode,
    forge: &PrForgeCheck,
) -> Result<DeliveryRoute, OrbitError> {
    let route = resolve_delivery_route(rt, tasks, mode)?;
    if tasks.len() > 1
        && (route.opens_pull_request()
            || has_single_task_delivery(&resolved_job_spec(rt, &route.job_name)?))
    {
        require_single_delivery_task(
            tasks
                .iter()
                .map(|task| &task.id)
                .collect::<BTreeSet<_>>()
                .len(),
        )?;
    }
    if route.opens_pull_request() {
        forge.require(rt.base())?;
    }
    Ok(route)
}

/// What the checkout has instead of a forge remote, or `None` when one of
/// its remotes names a network host. `git remote -v` reports URLs after
/// `insteadOf` rewriting, which is what `gh` sees too. A forge host is not
/// further identified: GitHub Enterprise hosts and SSH host aliases are
/// known only to `gh` and `ssh`, so any network host is given the benefit
/// of the doubt and only a remote set that cannot reach a forge is refused.
fn missing_forge_remote(rt: &Base) -> Option<String> {
    let repo_root = &rt.paths().repo_root;
    let env = orbit_common::EnvSnapshot::capture();
    let config_stamp = GitRemoteConfigStamp::capture(repo_root, &env);
    if let Some(stamp) = &config_stamp
        && let Some(cached) = cached_forge_remote(repo_root, stamp)
    {
        return cached;
    }
    tracing::trace!(target: "orbit.core.pr_forge", "probe git remotes");
    let listed = match run_git(&env, repo_root, &["remote", "-v"]) {
        Ok(output) if output.success => output.stdout,
        Ok(output) => {
            tracing::warn!(
                repo_root = %repo_root.display(),
                "cannot list Git remotes for PR admission: {}",
                output.stderr.trim()
            );
            return None;
        }
        Err(error) => {
            tracing::warn!(
                repo_root = %repo_root.display(),
                "cannot list Git remotes for PR admission: {error}"
            );
            return None;
        }
    };
    let result = parse_missing_forge_remote(&listed);
    if let Some(stamp) = config_stamp
        && stamp.has_no_includes()
    {
        remember_forge_remote(repo_root, stamp, result.clone());
    }
    result
}

fn parse_missing_forge_remote(listed: &str) -> Option<String> {
    let mut remotes: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for line in listed.lines() {
        let Some((name, rest)) = line.split_once('\t') else {
            continue;
        };
        let url = rest
            .rsplit_once(' ')
            .map_or(rest, |(url, _direction)| url)
            .trim();
        if git_remote_network_host(url).is_some() {
            return None;
        }
        remotes.entry(name).or_default().insert(url);
    }
    if remotes.is_empty() {
        return Some("this checkout has no Git remote".to_string());
    }
    let described = remotes
        .iter()
        .flat_map(|(name, urls)| {
            urls.iter().map(move |url| {
                // A local path carries no credentials and is the fact the
                // operator needs; anything else is shown redacted.
                let shown = match redact_git_remote(url) {
                    local if local == "<local-path>" => (*url).to_string(),
                    shown => shown,
                };
                format!("{name} → {shown}")
            })
        })
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "no remote of this checkout names a network host ({described})"
    ))
}

fn contains_ascii_case_insensitive(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

fn resolve_git_dirs(dot_git: &std::path::Path) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let meta = std::fs::metadata(dot_git).ok()?;
    if meta.is_dir() {
        return Some((dot_git.to_path_buf(), dot_git.to_path_buf()));
    }
    let text = std::fs::read_to_string(dot_git).ok()?;
    let target = text.lines().next()?.trim().strip_prefix("gitdir:")?.trim();
    if target.is_empty() {
        return None;
    }
    let git_dir = if std::path::Path::new(target).is_absolute() {
        std::path::PathBuf::from(target)
    } else {
        dot_git.parent()?.join(target)
    };
    let common_dir = match std::fs::read_to_string(git_dir.join("commondir")) {
        Ok(rel) => {
            let rel = rel.trim();
            if rel.is_empty() {
                git_dir.clone()
            } else if std::path::Path::new(rel).is_absolute() {
                std::path::PathBuf::from(rel)
            } else {
                git_dir.join(rel)
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => git_dir.clone(),
        Err(_) => return None,
    };
    Some((git_dir, common_dir))
}

fn config_file_meta(path: &std::path::Path) -> std::io::Result<Option<ConfigFileMeta>> {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    #[cfg(unix)]
    let (dev, ino) = {
        use std::os::unix::fs::MetadataExt;
        (meta.dev(), meta.ino())
    };
    Ok(Some(ConfigFileMeta {
        len: meta.len(),
        modified: meta.modified().ok(),
        #[cfg(unix)]
        dev,
        #[cfg(unix)]
        ino,
    }))
}

fn cached_forge_remote(
    repo_root: &std::path::Path,
    stamp: &GitRemoteConfigStamp,
) -> Option<Option<String>> {
    let entries = FORGE_REMOTE_CACHE.lock().ok()?;
    entries
        .iter()
        .find(|entry| entry.repo_root == repo_root && entry.stamp == *stamp)
        .map(|entry| entry.result.clone())
}

fn remember_forge_remote(
    repo_root: &std::path::Path,
    stamp: GitRemoteConfigStamp,
    result: Option<String>,
) {
    if let Ok(mut entries) = FORGE_REMOTE_CACHE.lock() {
        entries.retain(|entry| entry.repo_root != repo_root);
        entries.push_front(CachedForgeRemote {
            repo_root: repo_root.to_path_buf(),
            stamp,
            result,
        });
        entries.truncate(MAX_CACHED_FORGE_REMOTES);
    }
}

/// Jobs whose live runs hold the delivery slot of every task in their
/// `input.task_ids`: those declaring `spec.task_delivery`.
///
/// Shipped names are read from the binary's own assets, which is what
/// name-based execution runs (L-0060) even where the workspace catalog was
/// never seeded; every other name from the active catalog, plugin layer
/// included.
pub(crate) fn task_delivery_job_ids(rt: &Host) -> Result<BTreeSet<String>, OrbitError> {
    let mut ids = BTreeSet::new();
    for (name, _) in DEFAULT_JOB_FILES {
        if shipped_job_spec(name)?.holds_task_delivery() {
            ids.insert((*name).to_string());
        }
    }
    for (name, _, spec) in load_v2_job_assets(rt)?.iter() {
        if !is_default_job_name(name) && spec.holds_task_delivery() {
            ids.insert(name.to_string());
        }
    }
    Ok(ids)
}

/// Resolve the job that delivers `tasks` together in `mode`.
///
/// Refused, never defaulted: a malformed or conflicting selection, a job
/// no active catalog layer provides (naming its plugin when one is
/// installed but not serving), a subroutine, or a job whose
/// `task_delivery.modes` does not include `mode` — except
/// `task_local_pipeline` selected in a PR ship, which delivers locally.
pub(crate) fn resolve_delivery_route(
    rt: &Host,
    tasks: &[Task],
    mode: ShipMode,
) -> Result<DeliveryRoute, OrbitError> {
    let Some((job, task_id)) = bundle_selection(tasks)? else {
        return Ok(DeliveryRoute {
            job_name: format!("task_{}_pipeline", mode.as_input_value()),
            selected: false,
            plugin: None,
        });
    };
    let refuse = |reason: String| {
        OrbitError::InvalidInput(format!(
            "task '{task_id}' selects delivery job '{job}' (tag \
                 `{DELIVERY_JOB_TAG_PREFIX}{job}`), which {reason}; it will not be shipped \
                 through the default pipeline instead"
        ))
    };
    let (spec, plugin) = match selected_delivery_spec(rt, job) {
        Ok(found) => found,
        Err(OrbitError::NotFound { .. }) => {
            return Err(refuse(match rt.plugin_load().inactive_job_owner(job) {
                Some(owner) => format!(
                    "plugin '{}' ships, but that plugin {}; enable it or remove the tag",
                    owner.plugin, owner.state
                ),
                None => "no active plugin or workspace job provides and no installed \
                             plugin ships; install and enable its plugin or remove the tag"
                    .to_string(),
            }));
        }
        Err(error) => return Err(error),
    };
    if spec.kind != JobKind::Workflow {
        return Err(refuse(format!(
            "declares `kind: {}` and cannot be dispatched",
            spec.kind
        )));
    }
    // A local selection needs no forge, so it is honoured in a PR ship.
    let local_in_pr = mode == ShipMode::Pr
        && job == workflow::TASK_LOCAL_PIPELINE_JOB
        && spec.delivers_mode(ShipMode::Local);
    if !spec.delivers_mode(mode) && !local_in_pr {
        return Err(refuse(format!(
            "does not declare `spec.task_delivery.modes` containing '{}'",
            mode.as_input_value()
        )));
    }
    Ok(DeliveryRoute {
        job_name: job.to_string(),
        selected: true,
        plugin,
    })
}

/// The spec a selected job name executes under, and the active plugin
/// contributing it, if any.
fn selected_delivery_spec(rt: &Host, job: &str) -> Result<(JobV2, Option<String>), OrbitError> {
    if is_default_job_name(job) {
        return Ok((resolved_job_spec(rt, job)?, None));
    }
    let (path, spec) = load_v2_job_asset_by_name(rt, job)?;
    let plugin = rt.plugin_load().active_job_owner(&path).map(str::to_string);
    Ok((spec, plugin))
}

/// `git_commit` defaults to the singleton `all` scope in both PR and local
/// leaves. Recognize renamed snapshots and inline/nested actions by contract;
/// per-task commit jobs and coordinators dispatching children remain supported.
fn has_single_task_delivery(spec: &JobV2) -> bool {
    any_target(&spec.steps, &|action, input| {
        action == "git_commit"
            && input
                .and_then(|input| input.get("scope"))
                .and_then(serde_json::Value::as_str)
                .is_none_or(|scope| scope == "all")
    })
}

fn any_target(
    steps: &[JobV2Step],
    predicate: &impl Fn(&str, Option<&serde_json::Value>) -> bool,
) -> bool {
    steps.iter().any(|step| match &step.body {
        JobV2StepBody::TargetRef(target) => target
            .target
            .strip_prefix("activity:")
            .is_some_and(|action| predicate(action, target.default_input.as_ref())),
        JobV2StepBody::Target(target) => match &target.spec {
            ActivityV2Spec::Deterministic(spec) => {
                predicate(&spec.action, target.default_input.as_ref())
            }
            ActivityV2Spec::AgentLoop(_) => false,
        },
        JobV2StepBody::Parallel { parallel } => any_target(&parallel.branches, predicate),
        JobV2StepBody::FanOut { fan_out, .. } => {
            any_target(std::slice::from_ref(fan_out.worker.as_ref()), predicate)
        }
        JobV2StepBody::Loop { loop_ } => any_target(&loop_.steps, predicate),
    })
}

/// Validate the effective singleton task selection before admission effects, and
/// normalize repeated IDs so the implementation loop runs once per task.
pub(crate) fn normalize_delivery_input(
    spec: &JobV2,
    input: &mut serde_json::Value,
) -> Result<(), OrbitError> {
    if !has_single_task_delivery(spec) {
        return Ok(());
    }
    let task_ids = input
        .get("task_ids")
        .or_else(|| spec.default_input.as_ref()?.get("task_ids"));
    if let Some(task_ids) = task_ids
        && task_ids.as_array().is_none_or(|ids| !ids.is_empty())
    {
        let ids = parse_task_ids(&serde_json::json!({"task_ids": task_ids}))?;
        require_single_delivery_task(ids.len())?;
        if input.is_null() {
            *input = serde_json::json!({});
        }
        if !input.is_object() {
            return Err(OrbitError::InvalidInput(
                "job input must be an object".into(),
            ));
        }
        input["task_ids"] = serde_json::json!(ids);
    }
    Ok(())
}

/// Admission must reject unsupported singleton bundles before any delivery effects.
pub(crate) fn require_single_delivery_task(count: usize) -> Result<(), OrbitError> {
    if count > 1 {
        return Err(OrbitError::InvalidInput(
            "delivery with git_commit scope: all supports exactly one distinct task per run; \
             submit separate singleton PR or local runs (orbit run ship dispatches selections \
             as singletons). For bundled local delivery, use a custom pipeline with explicit \
             git_commit scope: per_task and compatible per-task validation, no-diff and recovery; \
             task_local_pipeline is a singleton leaf"
                .to_string(),
        ));
    }
    Ok(())
}

/// Whether a task with `tags` would ship through the PR pipeline in `mode`,
/// read from the tags alone so discovery need not hydrate the task. A
/// malformed selection is left to [`resolve_delivery_route`].
pub(crate) fn tags_route_through_pr_pipeline(tags: &[String], mode: ShipMode) -> bool {
    mode == ShipMode::Pr
        && matches!(
            delivery_job_selection(tags),
            Ok(None | Some(workflow::TASK_PR_PIPELINE_JOB))
        )
}

/// The one job every task of a bundle selects, with a task naming it, or
/// `None` when no task selects one. Tasks that disagree — including a task
/// with no selection bundled beside one with a selection — are refused: the
/// gate dispatches a single job for the whole bundle.
fn bundle_selection(tasks: &[Task]) -> Result<Option<(&str, &str)>, OrbitError> {
    let mut selections = Vec::with_capacity(tasks.len());
    for task in tasks {
        let selection = task
            .delivery_job_selection()
            .map_err(|error| OrbitError::InvalidInput(format!("task '{}': {error}", task.id)))?;
        selections.push((task.id.as_str(), selection));
    }
    let Some(&(first_task, first)) = selections.first() else {
        return Ok(None);
    };
    if let Some(&(other_task, other)) = selections.iter().find(|(_, other)| *other != first) {
        let describe = |selection: Option<&str>| {
            selection.map_or_else(
                || "the default pipeline".to_string(),
                |job| format!("'{job}'"),
            )
        };
        return Err(OrbitError::InvalidInput(format!(
            "bundled tasks select different delivery jobs: task '{first_task}' selects {}, task \
             '{other_task}' selects {}; ship them separately",
            describe(first),
            describe(other)
        )));
    }
    Ok(first.map(|job| (job, first_task)))
}

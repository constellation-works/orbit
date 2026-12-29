//! Registered tool authorization, capability enforcement, filesystem policy
//! context, and redaction helpers on [`Host`].

use orbit_common::OrbitError;
use orbit_common::fs::git::{GIT_LOCAL_TIMEOUT, git_command, git_common_dir, run_git};
use orbit_common::governance::authorization::{
    INPUT_DEPENDENT_OPERATION_FLOORS, TASK_LINK_DELIVERY_OPERATION_ID,
};
use orbit_tools::ToolContext;
use orbit_types::tool::ToolSessionContext;
use orbit_types::workflow::tool_allowed;
use serde_json::Value;
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use crate::base::path::paths;
use crate::base::path::paths::git_location_override_set;
use crate::base::{Base, managed_env, policy};
use crate::host::Host;
use crate::stored::Stored;

const ACTIVE_CHECKOUT_ROOT_CACHE_LIMIT: usize = 256;

static ACTIVE_CHECKOUT_ROOT_CACHE: OnceLock<Mutex<ActiveCheckoutRootCache>> = OnceLock::new();

/// Which trusted inputs Core may use when applying its capability registry.
///
/// Ordinary in-process and CLI calls may resolve capabilities from both their
/// session context and the process envelope. MCP calls must use only the grants
/// carried by their trusted session context: an empty or agent-only MCP session
/// cannot inherit operator authority from the server process that hosts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapabilityEnforcement {
    Enforce,
    McpSessionOnly,
}

impl Stored {
    /// A registered-but-inactive entry is refused before it runs.
    ///
    /// The plugin host keeps a refused plugin's tool *names* on the registry
    /// so a caller that names one is told why rather than told the tool does
    /// not exist (design `docs/design/plugins/2_design.md` §4.1, §4.8). That
    /// only holds if inactive also means uncallable, which is here: the
    /// registry is the one place every workspace caller passes through.
    /// Enforce a persisted tool disable before built-in application dispatch.
    /// A family operation is disabled with its family, the tool an operator
    /// names.
    pub fn check_tool_enabled(&self, name: &str) -> Result<(), OrbitError> {
        let tool = orbit_types::tool::tool_family_of_operation(name)
            .map_or(name, |(family, _)| family.name);
        if let Some(stored) = self
            .stores()
            .host_store()
            .read()
            .and_then(|snapshot| snapshot.tool().get(tool))?
            && !stored.enabled
        {
            return Err(OrbitError::Execution(format!(
                "tool '{tool}' is disabled; enable it with: orbit tool enable {tool}"
            )));
        }
        Ok(())
    }
}

impl Host {
    /// The first half of the admission dispatch and dry-run share: the tool
    /// is enabled and active. This never invokes a tool implementation.
    ///
    /// Returns the run of a resident cycle reading drain status or the
    /// claim inspection. Whether its mandate covers this workspace (and, for
    /// claims, grants `recover`) is a resident use case, so the caller
    /// answers it and passes the answer to
    /// [`Self::authorize_admitted_tool`].
    pub fn admit_registered_tool(
        &self,
        name: &str,
        input: &Value,
        tool_context: &ToolContext,
    ) -> Result<Option<String>, OrbitError> {
        self.stored().check_tool_enabled(name)?;
        check_tool_active(self.tool_registry(), name)?;
        Ok(if policy::is_resident_drain_observation_call(name, input) {
            resident_cycle_run_id(tool_context)
        } else {
            None
        })
    }

    /// The second half: the capability row and the input-dependent
    /// capability floors, for a call [`Self::admit_registered_tool`] left to
    /// the capability chokepoint.
    ///
    /// ORB-10453: the capability chokepoint. Every tool caller in the
    /// workspace reaches the registry through this function, so this is the
    /// only place a governed tool operation is authorized — a per-command
    /// guard would be reopened by the next entry point that skips it.
    ///
    /// A live resident cycle may read drain readiness (`orbit.workflow.auto`
    /// action `status`) in its covered workspaces without operator
    /// capability, and the claim inspection (`orbit.drain.claims`) when its
    /// grant holds `recover`; controls and every other caller stay held to
    /// the row.
    /// `resident_drain_status` is that answer for this call.
    pub fn authorize_admitted_tool(
        &self,
        name: &str,
        input: &Value,
        tool_context: &ToolContext,
        capability_enforcement: CapabilityEnforcement,
        resident_drain_status: bool,
    ) -> Result<(), OrbitError> {
        if !resident_drain_status {
            self.authorize_tool_operation(
                name,
                &tool_context.session_context,
                capability_enforcement,
            )?;
        }
        // Domain extensions preserve the authority of the operations they expose.
        // Discovery and a client-supplied mode never grant operator capabilities.
        if name == "orbit.pipeline.invoke"
            && !orbit_tools::has_pipeline_child_admission(tool_context)
        {
            self.authorize_tool_operation_recording(
                "orbit.workflow.ship",
                &tool_context.session_context,
                capability_enforcement,
                true,
                Some(name),
            )?;
        }
        // `machine.delivery.agent_link` opens the delivery link floor, alone,
        // to an identified agent session. Every other floor the input meets
        // still applies, and the handler records the admission.
        let link_opened = INPUT_DEPENDENT_OPERATION_FLOORS.iter().any(|floor| {
            floor.operation == TASK_LINK_DELIVERY_OPERATION_ID && floor.applies(name, input)
        }) && self.delivery_link_open_to(
            &tool_context.session_context,
            &self.session_record_actor(
                &tool_context.session_context,
                resident_cycle_run_id(tool_context).as_deref(),
                None,
                tool_context.agent_name.as_deref(),
                tool_context.model_name.as_deref(),
            ),
        )?;
        self.authorize_floors_except(
            name,
            input,
            &tool_context.session_context,
            capability_enforcement,
            link_opened.then_some(TASK_LINK_DELIVERY_OPERATION_ID),
        )
    }

    /// Input-dependent floors, refused (never stripped) for a caller without
    /// the operation. A route that runs a tool without the registry's
    /// admission, such as a resident cycle's brokered host-side action, still
    /// applies them.
    pub fn authorize_input_floors(
        &self,
        name: &str,
        input: &Value,
        session_context: &ToolSessionContext,
        capability_enforcement: CapabilityEnforcement,
    ) -> Result<(), OrbitError> {
        self.authorize_floors_except(name, input, session_context, capability_enforcement, None)
    }

    /// [`Self::authorize_input_floors`], leaving out the one operation the
    /// caller was already admitted to by other means.
    fn authorize_floors_except(
        &self,
        name: &str,
        input: &Value,
        session_context: &ToolSessionContext,
        capability_enforcement: CapabilityEnforcement,
        admitted: Option<&str>,
    ) -> Result<(), OrbitError> {
        for floor in INPUT_DEPENDENT_OPERATION_FLOORS
            .iter()
            .filter(|floor| floor.applies(name, input) && Some(floor.operation) != admitted)
        {
            let act_target = match (name, floor.operation) {
                (
                    "orbit.auto_task.update" | "orbit.auto_task.mint" | "orbit.pipeline.invoke",
                    "orbit.routine.control",
                ) => Some(name),
                _ => None,
            };
            self.authorize_tool_operation_recording(
                floor.operation,
                session_context,
                capability_enforcement,
                !floor.handler_records,
                act_target,
            )
            .map_err(|error| match (error, floor.remedy) {
                (OrbitError::CapabilityDenied(message), Some(remedy)) => {
                    OrbitError::CapabilityDenied(format!("{message} {remedy}"))
                }
                (other, _) => other,
            })?;
        }
        Ok(())
    }
}

/// Memoised definitively resolved checkout roots, keyed by `(canonical cwd,
/// canonical repo root, GIT_CEILING_DIRECTORIES)`. Verified ownership (whether
/// owned or unowned) does not change for the life of a process under the same
/// discovery ceiling, so a long-lived server running from another checkout
/// pays any git fallback once per key instead of on every tool call. Transient
/// probe failures (timeouts, spawn errors) are never memoised, so one transient
/// outage cannot poison the pair.
type ActiveCheckoutRootCache = HashMap<(PathBuf, PathBuf, Option<OsString>), Option<PathBuf>>;

enum GitfileResolution {
    Owned(PathBuf),
    NoGitAncestor,
    NeedsGitProbe,
}

enum CheckoutProbe<T> {
    Definite(T),
    Transient,
}

fn resident_cycle_run_id(tool_context: &ToolContext) -> Option<String> {
    tool_context
        .orbit_host
        .as_ref()
        .and_then(|host| host.task_scope().run_id)
        .or_else(|| {
            tool_context
                .activity_binding
                .as_ref()
                .map(|binding| binding.job_run_id.clone())
        })
        .or_else(|| managed_env::managed_run_context_run_id_from_env(&tool_context.env))
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty())
}

/// Reject scrubbed protocol identities without exempting arbitrary hash-shaped
/// secrets from redaction. Nested receipt, candidate and review identities are
/// included; prose may legitimately contain a redaction placeholder.
pub fn corrupted_drain_identity(value: &Value) -> Option<&str> {
    match value {
        Value::Object(fields) => fields.iter().find_map(|(key, value)| {
            let identity = matches!(
                key.as_str(),
                "commit" | "commits" | "tree" | "sha256" | "digest"
            ) || [
                "_fingerprint",
                "_commit",
                "_commits",
                "_tree",
                "_sha",
                "_sha256",
                "_hash",
                "_digest",
            ]
            .iter()
            .any(|suffix| key.ends_with(suffix));
            if identity && contains_env_redaction(value) {
                Some(key.as_str())
            } else {
                corrupted_drain_identity(value)
            }
        }),
        Value::Array(items) => items.iter().find_map(corrupted_drain_identity),
        _ => None,
    }
}

fn contains_env_redaction(value: &Value) -> bool {
    match value {
        Value::String(text) => text.contains("[REDACTED_ENV]"),
        Value::Array(items) => items.iter().any(contains_env_redaction),
        _ => false,
    }
}

/// Evaluate activity policy without emitting a mutation event. Real dispatch
/// records a refusal; dry-run only reports the decision.
pub fn check_activity_tool_policy(
    name: &str,
    tool_context: &ToolContext,
) -> Result<(), OrbitError> {
    if !tool_context.allowed_tools.is_empty() && !tool_allowed(name, &tool_context.allowed_tools) {
        return Err(OrbitError::PolicyDenied(format!(
            "tool '{}' is not in the activity allowlist",
            orbit_types::tool::tool_call_name(name)
        )));
    }
    if let Some(policy) = tool_context
        .tool_deny_policy
        .as_ref()
        .filter(|policy| policy.denies(name))
    {
        return Err(OrbitError::PolicyDenied(policy.denial_message(name)));
    }
    Ok(())
}

/// Refuse a *plugin* entry the host registered inactive, reporting the
/// diagnostic the loader recorded (a missing grant, an unmet `requires`).
///
/// Scoped to plugin-backed entries on purpose. `Inactive` means two different
/// things in this registry: for a built-in it means "not on the agent tool
/// surface", which an operator may still call and which
/// `ensure_tool_agent_facing` decides; for a plugin tool it means the plugin
/// was refused at load, and nothing may call it until the operator fixes what
/// the diagnostic names (design `docs/design/plugins/2_design.md` §4.1).
pub fn check_tool_active(
    registry: &orbit_tools::ToolRegistry,
    name: &str,
) -> Result<(), OrbitError> {
    if registry.is_active(name) {
        return Ok(());
    }
    match registry.plugin_binding(name) {
        Some(binding) => Err(OrbitError::PolicyDenied(
            binding.diagnostic.clone().unwrap_or_else(|| {
                format!("plugin tool '{name}' is registered but inactive on this host")
            }),
        )),
        None => Ok(()),
    }
}

/// Fill the trusted runtime-owned pieces of a registered tool's filesystem
/// policy context without replacing an explicitly supplied activity context.
///
/// CLI-backed activities call this before registry dispatch so `proc.spawn`
/// receives the same canonical checkout and policy engine as in-process
/// activities. The registry chokepoint calls it again for ordinary filesystem
/// tools, making the operation idempotent while preserving fail-closed profile
/// handling when the managed envelope omitted `ORBIT_ACTIVITY_FS_PROFILE`.
pub fn populate_filesystem_policy_context(
    runtime: &Base,
    tool_context: &mut ToolContext,
) -> Result<(), OrbitError> {
    tool_context.env = runtime.env().clone();
    if tool_context.workspace_root.is_none() {
        tool_context.workspace_root = resolve_workspace_root_from_context(runtime, tool_context)?;
    }
    if tool_context.policy_engine.is_none() {
        tool_context.policy_engine = Some(Arc::new(runtime.policy_engine().clone()));
    }
    if tool_context.fs_profile.is_none() {
        tool_context.fs_profile = read_activity_fs_profile_from_env(runtime.env());
    }
    Ok(())
}

/// Task scope is supplied by the caller (host or trusted run envelope).
///
/// Cwd-inside-repo is not a task selector: scanning the table and returning
/// the first row was both arbitrary and unused by root resolution.
pub fn resolve_task_id_from_context(
    runtime: &Base,
    tool_context: &ToolContext,
) -> Result<Option<String>, OrbitError> {
    if let Some(binding) = tool_context.activity_binding.as_ref() {
        return Ok(binding
            .task_id
            .as_deref()
            .and_then(managed_env::non_empty)
            .map(ToOwned::to_owned));
    }
    Ok(managed_env::managed_run_context_task_id_from_env(
        runtime.env(),
    ))
}

fn resolve_workspace_root_from_context(
    runtime: &Base,
    tool_context: &ToolContext,
) -> Result<Option<PathBuf>, OrbitError> {
    let canonical_repo_root = canonical_repo_root(runtime);
    if let Some(workspace_root) = active_git_checkout_root(&canonical_repo_root, tool_context) {
        return Ok(Some(workspace_root));
    }
    Ok(Some(canonical_repo_root))
}

fn canonical_repo_root(runtime: &Base) -> PathBuf {
    runtime
        .paths()
        .repo_root
        .canonicalize()
        .unwrap_or_else(|_| runtime.paths().repo_root.clone())
}

fn active_checkout_root_cache() -> MutexGuard<'static, ActiveCheckoutRootCache> {
    ACTIVE_CHECKOUT_ROOT_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn active_git_checkout_root(
    canonical_repo_root: &Path,
    tool_context: &ToolContext,
) -> Option<PathBuf> {
    let cwd = tool_context.cwd.as_deref()?;
    let cwd = Path::new(cwd);
    let canonical_cwd = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    let cacheable = !git_location_override_set(&tool_context.env);
    let key = (
        canonical_cwd.clone(),
        canonical_repo_root.to_path_buf(),
        tool_context
            .env
            .var("GIT_CEILING_DIRECTORIES")
            .map(OsString::from),
    );
    if cacheable && let Some(cached) = active_checkout_root_cache().get(&key) {
        return cached.clone();
    }
    match active_git_checkout_root_uncached(
        &tool_context.env,
        canonical_repo_root,
        cwd,
        &canonical_cwd,
    ) {
        CheckoutProbe::Definite(resolved) => {
            if cacheable {
                let mut cache = active_checkout_root_cache();
                if cache.len() >= ACTIVE_CHECKOUT_ROOT_CACHE_LIMIT {
                    cache.clear();
                }
                cache.insert(key, resolved.clone());
            }
            resolved
        }
        CheckoutProbe::Transient => None,
    }
}

fn checkout_fast_paths_allowed(env: &orbit_common::Env) -> bool {
    !git_location_override_set(env) && env.var("GIT_CEILING_DIRECTORIES").is_none()
}

fn active_git_checkout_root_uncached(
    env: &orbit_common::Env,
    canonical_repo_root: &Path,
    cwd: &Path,
    canonical_cwd: &Path,
) -> CheckoutProbe<Option<PathBuf>> {
    // An ordinary path in the runtime checkout needs no git probes. A nested
    // checkout has its own .git marker, even when it is inside this path.
    if checkout_fast_paths_allowed(env) && canonical_cwd.starts_with(canonical_repo_root) {
        let nested_checkout = canonical_cwd
            .ancestors()
            .take_while(|ancestor| *ancestor != canonical_repo_root)
            .any(|ancestor| ancestor.join(".git").exists());
        if !nested_checkout {
            return CheckoutProbe::Definite(Some(canonical_repo_root.to_path_buf()));
        }
    }

    match linked_worktree_root_from_gitfile(env, canonical_cwd, canonical_repo_root) {
        GitfileResolution::Owned(checkout_root) => {
            return CheckoutProbe::Definite(Some(checkout_root));
        }
        // Outside any git repository (e.g. a dashboard daemon with `cwd=$HOME`),
        // there is no checkout to discover and no need to spawn `git`. Leave
        // uncached (`Transient`) so a directory later initialized with `git init`
        // is observed without staleness; the ancestor stat walk itself is cheap.
        GitfileResolution::NoGitAncestor => return CheckoutProbe::Transient,
        GitfileResolution::NeedsGitProbe => {}
    }

    let location_override = git_location_override_set(env);
    let (checkout_root, effective_common_dir) = if location_override {
        let Some((root, common)) = overridden_git_checkout(env, cwd) else {
            return CheckoutProbe::Transient;
        };
        (root, Some(common))
    } else {
        match git_checkout_root(env, cwd) {
            CheckoutProbe::Definite(root) => (root, None),
            CheckoutProbe::Transient => return CheckoutProbe::Transient,
        }
    };
    // Resolve the candidate and registered repository's intrinsic identity
    // without caller-supplied discovery limits or location overrides.
    let registered_env = orbit_common::Env::from_vars(env.vars().filter(|(name, _)| {
        !name.eq_ignore_ascii_case(std::ffi::OsStr::new("GIT_CEILING_DIRECTORIES"))
    }));
    let repo_common_dir = match canonical_git_common_dir(&registered_env, canonical_repo_root) {
        CheckoutProbe::Definite(dir) => dir,
        // The registered root is not a git repository at all, so no checkout can
        // share its common directory or be its inspection slot: definitively
        // unowned. A failed probe in a repository stays retryable.
        CheckoutProbe::Transient if !has_git_entry(canonical_repo_root) => {
            return CheckoutProbe::Definite(None);
        }
        CheckoutProbe::Transient => return CheckoutProbe::Transient,
    };
    // A linked worktree shares the runtime repository's common directory. A
    // source-inspection slot is a standalone repository the CLI runner
    // materialized for this repository, so it is recognized by its owned
    // layout instead; without it, a pilot's subprocesses would run in the
    // primary rather than at the pinned revision [ORB-13800].
    let checkout_common_dir = match canonical_git_common_dir(&registered_env, &checkout_root) {
        CheckoutProbe::Definite(dir) => dir,
        CheckoutProbe::Transient => return CheckoutProbe::Transient,
    };
    if effective_common_dir.is_some_and(|common| common != checkout_common_dir) {
        return CheckoutProbe::Definite(None);
    }
    let owned_checkout = checkout_common_dir == repo_common_dir
        || orbit_engine::activity_job::cli_runner::is_source_inspection_checkout(
            env,
            &repo_common_dir,
            &checkout_root,
        );
    CheckoutProbe::Definite(owned_checkout.then_some(checkout_root))
}

/// Whether `path` or an ancestor carries a `.git` entry (file or directory).
/// An unreadable entry counts as present, so the answer errs toward probing.
fn has_git_entry(path: &Path) -> bool {
    path.ancestors().any(|ancestor| {
        !matches!(
            ancestor.join(".git").symlink_metadata(),
            Err(error) if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            )
        )
    })
}

/// Answer the standard linked-worktree and non-repository cases from files,
/// without spawning git.
///
/// The nearest ancestor carrying a `.git` entry decides: only a `.git`
/// *file* whose `gitdir:`/`commondir` resolve to the main checkout rooted
/// at `canonical_repo_root` (see
/// [`crate::base::path::paths::resolve_main_repo_from_worktree_gitfile`]) proves the
/// ancestor is an owned linked worktree. When no ancestor holds a `.git` entry
/// at all (and no git location override is set), the directory is outside any
/// Git repository. The walk stops below a `GIT_CEILING_DIRECTORIES` entry, as
/// Git's discovery does. Every other shape — a `.git` directory, a submodule gitfile,
/// a worktree of another repository, or a registered checkout that is itself
/// linked (whose main root differs from `canonical_repo_root`) — falls back to
/// the git probes and stays identical to them.
fn linked_worktree_root_from_gitfile(
    env: &orbit_common::Env,
    canonical_cwd: &Path,
    canonical_repo_root: &Path,
) -> GitfileResolution {
    if git_location_override_set(env) {
        return GitfileResolution::NeedsGitProbe;
    }
    let ceilings = git_ceiling_directories(env);
    for ancestor in canonical_cwd.ancestors() {
        // Like Git, never examine a ceiling directory or anything above it.
        // The starting directory is always examined.
        if ancestor != canonical_cwd
            && ceilings
                .iter()
                .any(|ceiling| ceiling_names(ceiling, ancestor))
        {
            break;
        }
        let git_path = ancestor.join(".git");
        match git_path.symlink_metadata() {
            Ok(meta) => {
                if !meta.is_file() {
                    return GitfileResolution::NeedsGitProbe;
                }
                let Some(main_root) = paths::resolve_main_repo_from_worktree_gitfile(&git_path)
                else {
                    return GitfileResolution::NeedsGitProbe;
                };
                let registered = canonical_repo_root
                    .canonicalize()
                    .unwrap_or_else(|_| canonical_repo_root.to_path_buf());
                return if main_root == registered {
                    GitfileResolution::Owned(ancestor.to_path_buf())
                } else {
                    GitfileResolution::NeedsGitProbe
                };
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(_) => return GitfileResolution::NeedsGitProbe,
        }
    }
    GitfileResolution::NoGitAncestor
}

/// Whether `ceiling` names `ancestor` the way Git matches it: as native path
/// bytes, so a verbatim entry holding a `.`, `..` or doubled-separator
/// component never matches, while trailing separators are ignored. Lossy text
/// would treat a non-UTF-8 path and a distinct replacement-character spelling
/// as the same directory. `Path` equality would fold the verbatim spellings.
fn ceiling_names(ceiling: &Path, ancestor: &Path) -> bool {
    fn trimmed(path: &Path) -> &[u8] {
        let mut bytes = path.as_os_str().as_encoded_bytes();
        while let Some(stripped) = bytes.strip_suffix(b"/") {
            bytes = stripped;
        }
        if bytes.is_empty() { b"/" } else { bytes }
    }
    trimmed(ceiling) == trimmed(ancestor)
}

/// The absolute entries of `GIT_CEILING_DIRECTORIES`, resolved as Git does:
/// relative entries are ignored, and entries before the first empty entry are
/// symlink-resolved (an unresolvable one is dropped) while later ones are
/// taken as written.
fn git_ceiling_directories(env: &orbit_common::Env) -> Vec<PathBuf> {
    let Some(raw) = env.var("GIT_CEILING_DIRECTORIES") else {
        return Vec::new();
    };
    let mut seen_empty = false;
    let mut ceilings = Vec::new();
    for entry in std::env::split_paths(raw) {
        if entry.as_os_str().is_empty() {
            seen_empty = true;
        } else if entry.is_absolute() {
            if seen_empty {
                ceilings.push(entry);
            } else if let Ok(resolved) = entry.canonicalize() {
                ceilings.push(resolved);
            }
        }
    }
    ceilings
}

/// Read Git's overridden view for this discovery only. The returned paths
/// must still pass the independent ownership check before selecting a checkout.
fn overridden_git_checkout(env: &orbit_common::Env, cwd: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut command = git_command(
        env,
        cwd,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
        ],
    )
    .ok()?;
    for name in ["GIT_DIR", "GIT_COMMON_DIR", "GIT_WORK_TREE"] {
        if let Some(value) = env.var(name) {
            command.env(name, value);
        }
    }
    let output =
        orbit_common::process::run_bounded_capped(&mut command, GIT_LOCAL_TIMEOUT, 16 * 1024)
            .inspect_err(
                |error| tracing::debug!(%error, "could not resolve overridden Git checkout"),
            )
            .ok()?;
    if !output.status.success() {
        return None;
    }
    let mut lines = std::str::from_utf8(&output.stdout).ok()?.lines();
    let checkout = Path::new(lines.next()?).canonicalize().ok()?;
    let common = Path::new(lines.next()?).canonicalize().ok()?;
    lines.next().is_none().then_some((checkout, common))
}

/// The checkout `path` sits in; a git failure, timeout (logged) or malformed
/// answer is inconclusive and stays retryable.
fn git_checkout_root(env: &orbit_common::Env, path: &Path) -> CheckoutProbe<PathBuf> {
    let output = match run_git(env, path, &["rev-parse", "--show-toplevel"]) {
        Ok(output) => output,
        Err(error) => {
            if matches!(error, OrbitError::ProcessTimeout { .. }) {
                tracing::warn!("cannot resolve the Git checkout root: {error}");
            }
            return CheckoutProbe::Transient;
        }
    };
    // A failed or malformed answer is inconclusive: the ancestor walk already
    // ruled out "no repository", so a non-zero exit is a git failure, not proof
    // of non-ownership, and must stay retryable.
    if !output.success {
        return CheckoutProbe::Transient;
    }
    let Some(raw_path) = output.stdout.lines().next().map(str::trim) else {
        return CheckoutProbe::Transient;
    };
    if raw_path.is_empty() {
        return CheckoutProbe::Transient;
    }
    let path = PathBuf::from(raw_path);
    CheckoutProbe::Definite(path.canonicalize().unwrap_or(path))
}

/// Canonical common Git directory for `path`; any git failure or timeout
/// (logged for timeouts) is inconclusive and stays retryable.
fn canonical_git_common_dir(env: &orbit_common::Env, path: &Path) -> CheckoutProbe<PathBuf> {
    match git_common_dir(env, path) {
        Ok(common) => CheckoutProbe::Definite(common.canonicalize().unwrap_or(common)),
        Err(error) => {
            if matches!(error, OrbitError::ProcessTimeout { .. }) {
                tracing::warn!("cannot resolve the Git common dir: {error}");
            }
            CheckoutProbe::Transient
        }
    }
}

fn read_activity_fs_profile_from_env(env: &orbit_common::Env) -> Option<String> {
    let value = env
        .orbit_activity_fs_profile()
        .and_then(std::ffi::OsStr::to_str)?;
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed.to_string())
}

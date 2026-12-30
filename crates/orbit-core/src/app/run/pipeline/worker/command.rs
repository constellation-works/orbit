//! Worker command construction and the process-local re-exec permission.
//!
//! The production `orbit` binary marks itself from `main`; the CLI, MCP,
//! sweep clock, and dashboard all enter there. An unmarked library consumer
//! or test harness cannot build a self-reexec worker command, whatever its
//! executable path. Tests that dispatch runs substitute the worker program
//! through the `test-support` override. The old Cargo path heuristic was
//! removed because filename layout does not prove which entry point ran.

/// Test-only substitute for the detached worker program.
///
/// Production re-execs `current_exe` at `job run-pipeline-worker <run_id>`. A
/// test binary must never re-exec itself: libtest reads the worker argv as test
/// filters and recurses through the whole suite. Tests whose submissions reach
/// the spawn on another thread (e.g. a dashboard handler's blocking pool)
/// install one for the whole process with [`install_process_wide`] through the
/// `test-support` feature [ORB-12902].
#[cfg(any(test, feature = "test-support"))]
pub(crate) mod worker_command_override {
    use std::path::Path;
    use std::process::{Command, Stdio};
    use std::sync::{Mutex, PoisonError};

    /// Replaced with the submitted run id in every argv entry.
    pub const RUN_ID_PLACEHOLDER: &str = "{run_id}";

    static PROCESS_ARGV: Mutex<Option<Vec<String>>> = Mutex::new(None);

    /// Launch `argv` instead of this binary for every pipeline worker the
    /// process spawns from now on, on any thread. Each entry has
    /// [`RUN_ID_PLACEHOLDER`] replaced by the run id and the program runs from
    /// the run's workspace with the worker's usual log redirection.
    ///
    /// Last install wins, so a test binary should install one argv for all of
    /// its tests.
    #[cfg_attr(not(feature = "test-support"), allow(dead_code))]
    pub fn install_process_wide<I, S>(argv: I)
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        let argv = argv.into_iter().map(Into::into).collect::<Vec<_>>();
        *PROCESS_ARGV.lock().unwrap_or_else(PoisonError::into_inner) = Some(argv);
    }

    /// Whether a downstream test binary substituted the worker program.
    pub(crate) fn installed_process_wide() -> bool {
        PROCESS_ARGV
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
    }

    fn installed_argv() -> Option<Vec<String>> {
        PROCESS_ARGV
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn command(workspace: &Path, run_id: &str) -> Option<Command> {
        let argv = installed_argv()?;
        let mut parts = argv
            .iter()
            .map(|part| part.replace(RUN_ID_PLACEHOLDER, run_id));
        let program = parts.next()?;
        let mut command = Command::new(program);
        command
            .args(parts)
            .current_dir(workspace)
            .stdin(Stdio::null());
        Some(command)
    }
}

use orbit_common::env_vars;
use orbit_common::security::child_env::{
    MCP_MANAGED_BINDING_ENV_VARS, MCP_MANAGED_REGISTRY_ROOT_ENV, MCP_MANAGED_WORKSPACE_ENV,
};
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(test)]
use super::scope::contain_worker_command_with_availability;
use super::scope::{STRICT_WORKER_CONTAINMENT_ENV, WorkerLimits, contain_worker_command};
use super::*;
use crate::app::run::AutoDrainRequest;
use crate::app::run::pipeline_worker_file_name;
use crate::runtime::run_input::managed_run_context_from_env;

/// Set only by a production Orbit binary's `main` before it can submit runs.
/// A library consumer or libtest harness starts with this unset, regardless of
/// its executable name or where it was built.
static WORKER_REEXEC_ENABLED: AtomicBool = AtomicBool::new(false);

/// How this workspace launches a detached worker process.
///
/// Production re-execs this same `orbit` binary at the hidden worker
/// subcommand; workspace context comes from the child's cwd. The launch policy
/// that cannot be derived at the call site is whether the parent runtime was
/// pinned to a single root and which resource limits bound the worker, so this
/// carries both.
#[derive(Clone)]
pub(crate) struct WorkerCommandConfig {
    /// `--root` to forward to the worker, so the child opens the same global
    /// store the parent used to persist the run [ORB-10821]. `None` for the
    /// default split-root layout; see [`pipeline_worker_root_override`].
    root_override: Option<PathBuf>,
    /// Limits for the worker's own systemd scope [ORB-12903]; `None` launches
    /// it in the caller's cgroup.
    containment: Option<WorkerLimits>,
    strict_containment: bool,
    environment: Option<orbit_config::ExecutionEnvPolicy>,
    /// The launch metadata and audit inputs resolved at runtime open.
    env: orbit_common::Env,
    /// Config reader bound to the runtime's startup environment, used to
    /// verify effective configuration admission after a pre-claim worker exit.
    config: orbit_config::ConfigReader,
    /// Native child environment for the trusted user-scope probe.
    scope_environment: std::sync::Arc<[(std::ffi::OsString, std::ffi::OsString)]>,
}

impl WorkerCommandConfig {
    /// Launch policy without resource containment.
    pub(crate) fn for_paths(paths: &WorkspacePaths, env: &orbit_common::Env) -> Self {
        Self {
            root_override: pipeline_worker_root_override(paths).map(Path::to_path_buf),
            containment: None,
            strict_containment: false,
            environment: None,
            env: env.clone(),
            config: orbit_config::ConfigReader::from_startup(env),
            scope_environment: env
                .vars()
                .map(|(name, value)| (name.to_owned(), value.to_owned()))
                .collect(),
        }
    }

    pub(super) fn with_config_reader(mut self, config: orbit_config::ConfigReader) -> Self {
        self.config = config;
        self
    }

    pub(super) fn with_scope_environment(
        mut self,
        environment: std::sync::Arc<[(std::ffi::OsString, std::ffi::OsString)]>,
    ) -> Self {
        self.scope_environment = environment;
        self
    }

    /// The environment this worker config launches under.
    pub(crate) fn env(&self) -> &orbit_common::Env {
        &self.env
    }

    /// The config reader bound to this runtime's startup environment.
    pub(crate) fn config(&self) -> &orbit_config::ConfigReader {
        &self.config
    }

    /// Bound every worker this config launches by `limits`.
    pub(crate) fn contained(mut self, limits: Option<WorkerLimits>) -> Self {
        self.containment = limits;
        self
    }

    /// Apply the effective policy to this worker and all workers it starts.
    pub(crate) fn strict_containment(mut self, strict: bool) -> Self {
        self.strict_containment = strict;
        self
    }

    /// Carry runtime credentials into the trusted worker without changing the
    /// parent's environment. Explicit worker edits retain precedence.
    pub(crate) fn environment(mut self, policy: orbit_config::ExecutionEnvPolicy) -> Self {
        self.environment = Some(policy);
        self
    }

    /// Limits and runtime policy for a worker program the caller already built.
    /// Production launch uses [`Self::for_paths`] and [`Self::build`].
    #[cfg(test)]
    pub(crate) fn for_prepared_worker(
        limits: Option<WorkerLimits>,
        policy: orbit_config::ExecutionEnvPolicy,
        env: orbit_common::Env,
    ) -> Self {
        let config = orbit_config::ConfigReader::from_startup(&env);
        Self {
            root_override: None,
            containment: limits,
            strict_containment: false,
            environment: Some(policy),
            env,
            config,
            scope_environment: Default::default(),
        }
    }

    /// Apply the admitted policy, then contain the prepared program using an
    /// injected scope-availability result instead of the live systemd probe.
    #[cfg(test)]
    pub(crate) fn contain_prepared(
        &self,
        mut command: Command,
        run_id: &str,
        availability: Result<(), String>,
    ) -> Result<Command, OrbitError> {
        self.apply_launch_environment(&mut command);
        contain_worker_command_with_availability(
            command,
            run_id,
            self.containment.as_ref(),
            self.strict_containment,
            availability,
            true,
            &std::sync::Once::new(),
        )
    }

    /// The command that runs `run_id`'s worker from `workspace`.
    pub(crate) fn build(&self, workspace: &Path, run_id: &str) -> Result<Command, OrbitError> {
        let mut command = self.build_uncontained(workspace, run_id)?;
        self.apply_launch_environment(&mut command);
        contain_worker_command(
            command,
            run_id,
            self.containment.as_ref(),
            self.strict_containment,
            &self.scope_environment,
        )
    }

    /// Admitted runtime credentials (`pass` names and crew `env` sources) and
    /// the strict-containment flag.
    ///
    /// An edit already on `command`, including a removal, keeps precedence over
    /// the policy snapshot.
    fn apply_launch_environment(&self, command: &mut Command) {
        // A worker is its own run. Submitted from a managed process (a resident
        // cycle outside a sandbox, say), it must not inherit that run's binding
        // and activity policy, or its own tool calls would be judged as the
        // submitter's. The workspace and registry locators stay.
        if managed_run_context_from_env(&self.env) {
            for name in MCP_MANAGED_BINDING_ENV_VARS
                .iter()
                .copied()
                .filter(|name| {
                    ![MCP_MANAGED_WORKSPACE_ENV, MCP_MANAGED_REGISTRY_ROOT_ENV].contains(name)
                })
                .chain([env_vars::ORBIT_TASK_ID, "ORBIT_ACTIVE_TASK_ID"])
            {
                command.env_remove(name);
            }
        }
        if let Some(policy) = &self.environment {
            // Crew `env` sources ride along under their own names: the worker
            // composes each crew's agent environment from its own process
            // environment, and a scope admits them name-only.
            for (name, value) in policy
                .agent_subprocess_env(&[])
                .into_iter()
                .chain(policy.crew_source_env())
            {
                if !command
                    .get_envs()
                    .any(|(held, _)| held == OsStr::new(&name))
                {
                    command.env(name, value);
                }
            }
        }
        if self.strict_containment {
            command.env(STRICT_WORKER_CONTAINMENT_ENV, "1");
        } else {
            command.env_remove(STRICT_WORKER_CONTAINMENT_ENV);
        }
    }

    fn build_uncontained(&self, workspace: &Path, run_id: &str) -> Result<Command, OrbitError> {
        #[cfg(any(test, feature = "test-support"))]
        if let Some(command) = worker_command_override::command(workspace, run_id) {
            return Ok(command);
        }

        #[cfg(test)]
        {
            // A test binary must never re-exec itself, so an in-crate test
            // substitutes its own program and there is no `orbit` invocation
            // left to forward the pinned root to.
            let _pinned_root = self.root_override.as_deref();
            Err(OrbitError::Execution(
                "test pipeline worker requires an explicit worker command override".to_string(),
            ))
        }

        #[cfg(not(test))]
        {
            let current_exe = std::env::current_exe().map_err(|error| {
                OrbitError::Execution(format!("resolve current orbit executable: {error}"))
            })?;
            orbit_worker_command(
                current_exe,
                workspace,
                run_id,
                self.root_override.as_deref(),
            )
        }
    }
}

pub(crate) fn mark_process_as_pipeline_worker_binary() {
    WORKER_REEXEC_ENABLED.store(true, Ordering::Relaxed);
}

/// Return a stable path suitable for launching a fresh worker process.
///
/// Linux exposes a process whose executable inode was unlinked as
/// `/installed/path (deleted)`. That pseudo-path cannot be executed, but after
/// an atomic upgrade the original installed path names the replacement binary.
/// Preserve ordinary paths, including real filenames ending in ` (deleted)`.
#[cfg(not(test))]
pub(crate) fn resolve_pipeline_worker_executable(current_exe: PathBuf) -> PathBuf {
    // L-0084: deleted Linux executable paths must resolve through the installed replacement.
    #[cfg(target_os = "linux")]
    {
        use std::ffi::OsString;
        use std::os::unix::ffi::{OsStrExt, OsStringExt};

        let current_path_is_missing = matches!(
            std::fs::metadata(&current_exe),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        );
        if current_path_is_missing
            && let Some(installed_path) = current_exe
                .as_os_str()
                .as_bytes()
                .strip_suffix(b" (deleted)")
        {
            return PathBuf::from(OsString::from_vec(installed_path.to_vec()));
        }
    }

    current_exe
}

/// Forward `--root` only when the parent runtime is pinned to one directory
/// (`global_dir == orbit_dir`). That is the `--root` flag's contract: it pins
/// both the workspace and the global store. The default split-root layout
/// (`$HOME/.orbit` vs workspace `.orbit`) must keep this `None` — an explicit
/// `--root` would pin *both* roots and disconnect the worker from the global
/// registry database that contains the persisted run.
pub(crate) fn pipeline_worker_root_override(paths: &WorkspacePaths) -> Option<&Path> {
    (paths.global_dir == paths.orbit_dir).then_some(paths.global_dir.as_path())
}

#[cfg(not(test))]
pub(crate) fn configure_pipeline_worker_command(
    command: &mut Command,
    workspace: &Path,
    run_id: &str,
    root_override: Option<&Path>,
) {
    // [ORB-11998] `resolve_roots` prefers an `ORBIT_ROOT` env value over cwd
    // walk-up, so an inherited value — from the sweep clock's own service
    // environment, an operator's shell, or any other ambient source — would
    // silently redirect this worker to a different registered workspace than
    // the one `current_dir` below pins it to. Every worker gets an explicit
    // workspace identity, either via `--root` (pinned parent) or cwd (default
    // split-root layout), so `ORBIT_ROOT` must never be left to compete with
    // either.
    command.env_remove(env_vars::ORBIT_ROOT);
    if let Some(root) = root_override {
        // `--root` pins both stores.
        command.arg("--root").arg(root);
    }
    command
        .arg("job")
        .arg("run-pipeline-worker")
        .arg(run_id)
        .current_dir(workspace)
        .stdin(Stdio::null());
}

/// Give a detached worker its own coverage dump path when the parent inherited
/// `LLVM_PROFILE_FILE` (cargo-llvm-cov / instrumented CI).
///
/// The child is the same instrumented `orbit` binary. Sharing the parent's
/// profile file — or following a relative `LLVM_PROFILE_FILE` after cwd is
/// moved to the registered workspace — can stall or abort in CRT init, before
/// `main`, so the run never gets a PID and the worker log stays empty.
pub(crate) fn pipeline_worker_profile_file(
    logs_dir: &Path,
    run_id: &str,
    inherited: Option<&OsStr>,
) -> Result<Option<PathBuf>, OrbitError> {
    let Some(_) = inherited.filter(|value| !value.is_empty()) else {
        return Ok(None);
    };

    Ok(Some(
        logs_dir.join(pipeline_worker_file_name(run_id, ".%p.profraw")?),
    ))
}

/// The durable input one workspace drain carries for its whole window.
///
/// Every key here is *omitted* unless the caller asked for it, so a run's
/// persisted input records only the deviations from the job's own defaults —
/// which is what makes an omitted option indistinguishable from the behavior
/// that predated it. Pure, so the durable contract this shape represents can
/// be asserted without submitting a run.
pub(crate) fn workspace_auto_run_input(
    request: &AutoDrainRequest<'_>,
    allowed_crews: &[String],
) -> Result<Value, OrbitError> {
    let for_seconds = request.for_seconds;
    let max_active_leaf_runs = request.max_active_leaf_runs;
    let completion = request.completion;
    let approve_proposed = request.approve_proposed;
    let auto_fix = request.auto_fix;
    if max_active_leaf_runs == Some(0) {
        return Err(OrbitError::InvalidInput(
            "concurrency must be at least 1".to_string(),
        ));
    }
    let mut input = serde_json::Map::new();
    input.insert(
        "for_seconds".to_string(),
        json!(for_seconds.unwrap_or_default()),
    );
    // [ORB-11187] Blanket authorization: the drain re-lists the backlog every
    // pass, so this policy governs every task admitted for the whole window,
    // not only the ones visible at submission.
    if completion.completes() {
        input.insert(
            "completion".to_string(),
            Value::String(completion.as_input_value().to_string()),
        );
    }
    if let Some(max_active_leaf_runs) = max_active_leaf_runs {
        input.insert(
            "max_active_leaf_runs".to_string(),
            json!(max_active_leaf_runs),
        );
    }
    // [ORB-11242] Carried by the run itself, so every pipeline it admits
    // inherits the same window without re-deriving it from configuration.
    if !allowed_crews.is_empty() {
        input.insert("allowed_crews".to_string(), json!(allowed_crews));
    }
    // [ORB-14117] Like completion, the key's presence is the durable record
    // that an operator granted this drain approval authority over proposed
    // work; the task-pilot apply step verifies it before approving anything.
    if approve_proposed {
        input.insert("approve_proposed".to_string(), json!(true));
    }
    // Repair authority over the PRs the drain opens, forwarded to every leaf
    // like completion; it never authorizes a merge.
    if auto_fix {
        input.insert("auto_fix".to_string(), json!(true));
    }
    Ok(Value::Object(input))
}

/// Whether a downstream test binary substituted the worker program, so worker
/// launches must stay off the host's service manager like in-crate tests do.
pub(crate) fn worker_substituted_process_wide() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    {
        worker_command_override::installed_process_wide()
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        false
    }
}

/// Refuse re-exec unless the process entered through Orbit's production binary.
///
/// Re-executing a libtest harness at the worker argv can select the spawning
/// test again and fork without bound (2026-09-23 outage). Its `main` never sets
/// the marker. A test that submits runs must use the `test-support` override.
#[cfg(not(test))]
fn require_pipeline_worker_entry_point(enabled: bool) -> Result<(), OrbitError> {
    if enabled {
        Ok(())
    } else {
        Err(OrbitError::Execution(
            "refusing to re-exec this process as a pipeline worker: no production Orbit entry \
             point marked it worker-capable; tests must substitute the worker program with the \
             orbit-core `test-support` override"
                .to_string(),
        ))
    }
}

/// The production worker command: `current_exe` resolved to its launchable
/// path, after the production entry-point check, at the hidden worker subcommand.
#[cfg(not(test))]
pub(crate) fn orbit_worker_command(
    current_exe: PathBuf,
    workspace: &Path,
    run_id: &str,
    root_override: Option<&Path>,
) -> Result<Command, OrbitError> {
    orbit_worker_command_with_permission(
        WORKER_REEXEC_ENABLED.load(Ordering::Relaxed),
        current_exe,
        workspace,
        run_id,
        root_override,
    )
}

#[cfg(not(test))]
pub(crate) fn orbit_worker_command_with_permission(
    enabled: bool,
    current_exe: PathBuf,
    workspace: &Path,
    run_id: &str,
    root_override: Option<&Path>,
) -> Result<Command, OrbitError> {
    require_pipeline_worker_entry_point(enabled)?;
    let executable = resolve_pipeline_worker_executable(current_exe);
    let mut command = Command::new(executable);
    configure_pipeline_worker_command(&mut command, workspace, run_id, root_override);
    Ok(command)
}

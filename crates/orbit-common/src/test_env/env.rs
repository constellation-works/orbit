use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use crate::env_vars;

static ACTIVE_SCOPED_ENVS: AtomicUsize = AtomicUsize::new(0);

thread_local! {
    static SCOPED_ENV_HELD: Cell<bool> = const { Cell::new(false) };
}

/// The variables an `orbit-engine` managed run exports into every spawned
/// activity (see `orbit-engine/src/context/env.rs`): job/task/session
/// identity plus the "this is a managed run" marker. A test that asserts
/// unmanaged-run behavior (default human attribution, an unleased audit
/// context, …) is only correct when these are genuinely unset — a child of a
/// managed Orbit run inherits them all (ORB-10436).
pub const MANAGED_RUN_ENV: &[&str] = &[
    env_vars::ORBIT_RUN_ID,
    env_vars::ORBIT_TASK_ID,
    "ORBIT_ACTIVE_TASK_ID",
    env_vars::ORBIT_SESSION_ID,
    env_vars::ORBIT_MANAGED_RUN_CONTEXT,
    env_vars::ORBIT_WORKSPACE,
];

/// Every ambient variable a test-spawned `orbit` child process must not
/// inherit from the process that launched the suite.
///
/// [`unset`] and [`MANAGED_RUN_ENV`] defend *in-process* tests. A test that
/// spawns the `orbit` binary needs the same defense one level out, and the
/// stakes are higher: the child re-reads the environment from scratch, and
/// two of these variables are durable routing authority.
/// `ORBIT_REGISTRY_ROOT` selects the host-global registry regardless of
/// `HOME`, and `ORBIT_WORKSPACE` selects a registered workspace inside it
/// (see `orbit-runtime/src/resolve.rs` and
/// `orbit-cmd/src/registry_runtime.rs`). Both are honored only behind the
/// managed-run trust boundary — but an agent running the suite from inside a
/// managed Orbit run supplies exactly that boundary, so a fixture that resets
/// only `HOME`/`ORBIT_ROOT` still routes its writes into the *live* workspace.
/// That is not hypothetical: it created three real task records before it was
/// caught (ORB-11300).
///
/// Git's repository locators also outrank cwd. Scrub Git setup commands as
/// well as Orbit children: otherwise `git init` can initialize the parent's
/// repository, and a workflow worker can acquire the parent's fetch lock even
/// though its home and Orbit authority were isolated (ORB-13940).
///
/// Clearing the whole set — routing, managed-run trust, actor identity,
/// inherited sandbox grants, the managed MCP toolset stamp, and the plugin
/// broker socket — makes a fixture's authority a property of the fixture
/// rather than of how the suite was launched. A nested `orbit mcp serve`
/// unions that stamp into the tools it advertises, so a fixture's default
/// `tools/list` (and an update of that snapshot) would otherwise follow
/// whoever launched the suite. Apply it with [`clear_inherited_authority`]
/// *before* any variable a test sets on purpose, so the deliberate value wins.
pub const INHERITED_AUTHORITY_ENV: &[&str] = &[
    // Git repository and write destinations override a fixture's cwd.
    env_vars::GIT_DIR,
    env_vars::GIT_WORK_TREE,
    env_vars::GIT_COMMON_DIR,
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    // Durable routing: which registry, workspace, and data root the child
    // writes to. `ORBIT_REGISTRY_ROOT` and `ORBIT_WORKSPACE` outrank `HOME`.
    env_vars::ORBIT_ROOT,
    env_vars::ORBIT_REGISTRY_ROOT,
    env_vars::ORBIT_WORKSPACE,
    env_vars::ORBIT_WORKSPACE_CLAIM_TOKEN,
    env_vars::ORBIT_WORKTREE_ROOT,
    env_vars::ORBIT_JOB_DIR,
    env_vars::ORBIT_ACTIVITY_DIR,
    // The installation a child treats as the host's installed orbit, whose
    // supported state bounds the migrations a build may apply.
    env_vars::ORBIT_INSTALL_DIR,
    // Managed-run trust boundary and run identity. Clearing the marker alone
    // would be enough to disarm routing today; clearing the whole envelope
    // keeps the fixture correct if that coupling ever changes.
    env_vars::ORBIT_MANAGED_RUN_CONTEXT,
    env_vars::ORBIT_WORKER_CONTEXT_REQUIRED,
    env_vars::ORBIT_RUN_ID,
    env_vars::ORBIT_TASK_ID,
    "ORBIT_ACTIVE_TASK_ID",
    env_vars::ORBIT_SESSION_ID,
    env_vars::ORBIT_ACTIVITY_ID,
    env_vars::ORBIT_STEP_INDEX,
    // Actor identity and audit role attributed to the child's writes.
    env_vars::ORBIT_AGENT_NAME,
    env_vars::ORBIT_AGENT_MODEL,
    env_vars::ORBIT_AGENT_CREW,
    env_vars::ANTIGRAVITY_CONVERSATION_ID,
    env_vars::CLAUDE_CODE_SESSION_ID,
    env_vars::CODEX_SESSION_ID,
    env_vars::CODEX_THREAD_ID,
    env_vars::ORBIT_ACTOR,
    env_vars::ORBIT_OPERATOR,
    env_vars::ORBIT_TASK_ACTOR_KIND,
    // Sandbox and tool grants leased to the host activity, not to a fixture.
    env_vars::ORBIT_ACTIVITY_TOOLS,
    env_vars::ORBIT_ACTIVITY_TOOL_POLICY,
    env_vars::ORBIT_ACTIVITY_TOOLS_DENY,
    env_vars::ORBIT_ACTIVITY_NAME,
    env_vars::ORBIT_ACTIVITY_FS_PROFILE,
    env_vars::ORBIT_ACTIVITY_DEADLINE_UNIX_MS,
    // Advertised toolsets for the enclosing activity. Inherited, this changes
    // a fixture's default `tools/list`. A fixture that wants the stamp sets
    // it after this scrub.
    crate::security::child_env::ACTIVITY_MCP_TOOLSETS_ENV,
    env_vars::ORBIT_PROC_ALLOWED_PROGRAMS,
    env_vars::ORBIT_PROC_PROGRAM_POLICY,
    env_vars::ORBIT_PROC_DISALLOWED_PROGRAMS,
    env_vars::ORBIT_BIN,
    // Routes plugin tool calls to the enclosing run's host broker instead of
    // the fixture's own install; a fixture that needs a broker sets its own.
    env_vars::ORBIT_PLUGIN_BROKER,
    // The host's GitHub credential: a fixture's `gh` child, `orbit doctor`'s
    // GitHub probes included, must never act as the host's account.
    env_vars::GH_TOKEN,
    env_vars::GITHUB_TOKEN,
    env_vars::GH_ENTERPRISE_TOKEN,
    env_vars::GITHUB_ENTERPRISE_TOKEN,
    env_vars::GH_HOST,
    env_vars::GH_CONFIG_DIR,
];

struct ScopedEnvThreadOwner;

impl ScopedEnvThreadOwner {
    fn acquire() -> Self {
        SCOPED_ENV_HELD.with(|held| {
            assert!(
                !held.replace(true),
                "only one `ScopedEnv` may be held per scope; combine variables into one `scoped` call"
            );
        });
        Self
    }
}

impl Drop for ScopedEnvThreadOwner {
    fn drop(&mut self) {
        SCOPED_ENV_HELD.with(|held| held.set(false));
    }
}

/// Guard from [`require_durable_syncs`].
pub struct DurableSyncs(());

impl Drop for DurableSyncs {
    fn drop(&mut self) {
        crate::fs::io::DURABLE_SYNC_HOLDS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Restores the variables captured by [`unset`] when dropped.
///
/// Holds a process-wide lock for its lifetime, so concurrent tests cannot
/// interleave environment mutations. Keep the guard's scope tight — in
/// particular, drop it before an `.await` (`clippy::await_holding_lock`); the
/// env is typically read during synchronous construction, so binding it around
/// just that call is enough. A thread may hold only one `ScopedEnv` at a time;
/// creating another with [`scoped`] or [`unset`] panics. Combine the variables
/// into one [`scoped`] call.
#[must_use = "the environment is restored as soon as the guard is dropped"]
pub struct ScopedEnv {
    _thread_owner: ScopedEnvThreadOwner,
    _lock: MutexGuard<'static, ()>,
    saved: Vec<(String, Option<String>)>,
}

impl Drop for ScopedEnv {
    fn drop(&mut self) {
        // SAFETY: the guard still holds the process-wide lock here.
        unsafe {
            for (name, value) in &self.saved {
                match value {
                    Some(value) => crate::env::set_process_var(name, value),
                    None => crate::env::remove_process_var(name),
                }
            }
        }
        ACTIVE_SCOPED_ENVS.fetch_sub(1, Ordering::SeqCst);
    }
}

pub(crate) fn scoped_env_active() -> bool {
    ACTIVE_SCOPED_ENVS.load(Ordering::SeqCst) != 0
}

/// Restore real durability syncs, process-wide, until the returned guard drops.
///
/// Test runs set [`RELAXED_DURABILITY_ENV`](crate::fs::io::RELAXED_DURABILITY_ENV),
/// so `fs::io::sync_file`, `sync_file_data` and `sqlite_synchronous` skip
/// their flush. A test whose subject is the sync itself, or a durability or
/// crash-recovery path that should exercise the real call, holds this guard.
/// It is process-wide because a sync can run on another thread, so tests
/// running beside it only pay for real syncs again. A SQLite connection keeps
/// the level it was opened with, so take the guard before opening the store.
/// An `orbit` child the test spawns reads its own environment: remove the
/// variable from that child's command instead.
#[must_use = "real syncs last only while the guard lives"]
pub fn require_durable_syncs() -> DurableSyncs {
    crate::fs::io::DURABLE_SYNC_HOLDS.fetch_add(1, Ordering::SeqCst);
    DurableSyncs(())
}

/// Clear every [`INHERITED_AUTHORITY_ENV`] variable from a child command.
///
/// `clear` is the command builder's `env_remove`. Passing it as a closure
/// keeps this crate free of a test-harness dependency while still giving every
/// fixture one shared list to drift against:
///
/// ```ignore
/// let mut command = cargo_bin_cmd!("orbit");
/// test_env::clear_inherited_authority(|name| {
///     command.env_remove(name);
/// });
/// command.current_dir(work).env("HOME", home);
/// ```
pub fn clear_inherited_authority(mut clear: impl FnMut(&str)) {
    for name in INHERITED_AUTHORITY_ENV {
        clear(name);
    }
}

/// Clear `names` for the returned guard's lifetime, restoring prior values on
/// drop. Names that are already unset are restored as unset. A thread may hold
/// only one `ScopedEnv` at a time; combine variables into one [`scoped`] call.
pub fn unset<'a>(names: impl IntoIterator<Item = &'a str>) -> ScopedEnv {
    scoped(names.into_iter().map(|name| (name, None)))
}

/// Apply an explicit environment for the returned guard's lifetime, restoring
/// prior values on drop. `Some(value)` sets the variable, `None` clears it.
///
/// Use this instead of a bespoke set/restore pair whenever a test needs a
/// variable *present*: it captures the prior value the same way [`unset`] does
/// and takes the same process-wide lock, so a test that populates
/// `ORBIT_MANAGED_RUN_CONTEXT` cannot interleave with a sibling asserting the
/// unmanaged default (ORB-10540). A guard built here and a guard built by
/// [`unset`] are mutually exclusive; two independent locks would not be. A
/// thread may hold only one `ScopedEnv` at a time; creating another guard
/// panics, so combine all variables into one `scoped` call.
pub fn scoped<'a>(vars: impl IntoIterator<Item = (&'a str, Option<&'a str>)>) -> ScopedEnv {
    let thread_owner = ScopedEnvThreadOwner::acquire();
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    let lock = LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let requested = vars.into_iter().collect::<Vec<_>>();
    let current = crate::Env::capture();
    let saved = requested
        .iter()
        .map(|(name, _)| {
            (
                (*name).to_string(),
                current
                    .get(name)
                    .and_then(std::ffi::OsStr::to_str)
                    .map(str::to_owned),
            )
        })
        .collect::<Vec<_>>();
    // SAFETY: the guard holds the process-wide lock for the whole mutation
    // window, so no other guarded reader/writer runs concurrently.
    unsafe {
        for (name, value) in &requested {
            match value {
                Some(value) => crate::env::set_process_var(name, value),
                None => crate::env::remove_process_var(name),
            }
        }
    }
    ACTIVE_SCOPED_ENVS.fetch_add(1, Ordering::SeqCst);
    ScopedEnv {
        _thread_owner: thread_owner,
        _lock: lock,
        saved,
    }
}

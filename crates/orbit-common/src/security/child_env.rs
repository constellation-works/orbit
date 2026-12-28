//! Deterministic child environments for agent subprocesses.
//!
//! An agent subprocess is untrusted and keeps host network access, so its
//! environment is *composed from an allowlist* rather than filtered out of the
//! parent process. The distinction is the whole point of this module: a
//! denylist admits every name nobody thought to forbid, so a benignly named
//! credential (`DATABASE_URL`, an internal service URL, a per-team
//! `BILLING_ENDPOINT`) reaches the provider CLI even though the operator
//! configured `inherit = false`.
//!
//! Admission control here is therefore membership in an explicit set of names:
//! the documented baseline below, the operator's configured pass list, the
//! extras a provider declares it requires, and the named `ORBIT_*` execution
//! envelope below. The `ORBIT_` prefix is *not* a wildcard: privilege-bearing
//! names in that namespace (`ORBIT_OPERATOR`, `ORBIT_WORKSPACE_CLAIM_TOKEN`)
//! must not reach an untrusted child — including when a `pass`/`extras` list
//! names one explicitly, since that list can originate from an untrusted
//! source (a plugin manifest's `env_pass`) and not just operator config.
//! Credential-name and value-shape heuristics are deliberately *not*
//! consulted — they cannot classify names an operator's environment actually
//! uses, and treating them as a gate is what let the bypass exist.
//!
//! [`inherited_child_env_from`] is the explicit opt-out for an operator who really
//! does want full inheritance. Privilege-bearing `ORBIT_*` names are still
//! withheld: inheritance is not a way to hand `ORBIT_OPERATOR` or
//! `ORBIT_WORKSPACE_CLAIM_TOKEN` to a child.

use orbit_types::identity::{CrewEnvSource, CrewEnvVar};
use orbit_types::workflow::activity_job::Provider;
use std::collections::{BTreeMap, BTreeSet};

use super::operator_env::read_secret_file;
use crate::env_vars;
use crate::process::build_budget::WAIT_DIRECTORY_ENV;

/// The managed activity's wall-clock deadline, in milliseconds since the Unix
/// epoch. The CLI runner stamps it from the provider's own supervision bound,
/// so a nested `proc.spawn` can run as long as the activity has left, under the
/// configured ceiling, instead of the 60 s unscoped ceiling.
pub use crate::env_vars::ORBIT_ACTIVITY_DEADLINE_UNIX_MS as ACTIVITY_DEADLINE_ENV;
/// Opt-in MCP toolsets the activity's nested `orbit mcp serve` advertises
/// beside its own selection, comma-separated as `--toolset` takes them. The
/// dispatch stamps toolsets for the activity's resolved tools. A toolset
/// changes advertisement only and grants nothing: every call keeps its admission.
pub use crate::env_vars::ORBIT_ACTIVITY_MCP_TOOLSETS as ACTIVITY_MCP_TOOLSETS_ENV;
/// The deny-mode activity's name, used to name it in a denial.
pub use crate::env_vars::ORBIT_ACTIVITY_NAME as ACTIVITY_NAME_ENV;
/// Original activity budget, bounding build-admission deadline credit.
pub use crate::env_vars::ORBIT_ACTIVITY_TIMEOUT_MS as ACTIVITY_TIMEOUT_ENV;
/// Deny-mode activity tool policy marker (`deny`). Stamped only for an
/// activity that declares `tool_disallow_list`; absent means the legacy
/// `ORBIT_ACTIVITY_TOOLS` allowlist mode. [ORB-13315]
pub use crate::env_vars::ORBIT_ACTIVITY_TOOL_POLICY as ACTIVITY_TOOL_POLICY_ENV;
/// A deny-mode activity's disallow list, comma-separated. Always stamped in
/// deny mode, even when empty, so its absence can fail back to the allowlist.
pub use crate::env_vars::ORBIT_ACTIVITY_TOOLS_DENY as ACTIVITY_TOOLS_DENY_ENV;
/// Managed envelope names that a nested Codex MCP server needs for workspace
/// binding, attribution, and activity policy. These are names only;
/// Codex copies their values from the managed child environment.
pub use crate::env_vars::ORBIT_MANAGED_RUN_CONTEXT as MCP_MANAGED_CONTEXT_ENV;
/// Where a sandboxed agent's run plugin broker listens. A nested
/// `orbit mcp serve` reaches brokered tools (the claimed before-PR review
/// bridge among them) only through it, so Codex must forward it. The value
/// locates a socket and grants nothing: the broker authenticates every
/// connection by the kernel's peer identity against the run it was started
/// for, so a forwarded or forged path cannot borrow another run's authority.
pub use crate::env_vars::ORBIT_PLUGIN_BROKER as PLUGIN_BROKER_ENV;
/// Registry locator forwarded to a nested MCP server.
pub use crate::env_vars::ORBIT_REGISTRY_ROOT as MCP_MANAGED_REGISTRY_ROOT_ENV;
/// Job-run identity forwarded to a nested MCP server.
pub use crate::env_vars::ORBIT_RUN_ID as MCP_MANAGED_RUN_ID_ENV;
/// Source-inspection identity forwarded to a nested MCP server.
pub use crate::env_vars::ORBIT_SESSION_ID as MCP_MANAGED_SESSION_ID_ENV;
/// Logical workspace selector forwarded to a nested MCP server.
pub use crate::env_vars::ORBIT_WORKSPACE as MCP_MANAGED_WORKSPACE_ENV;

/// Runtime context every supported provider CLI needs in order to start.
///
/// Kept explicit so the effective floor of a child environment is reviewable
/// instead of being whatever the dispatching process happened to inherit.
/// Every entry is non-credential process context — login identity, filesystem
/// locations, locale, terminal shape. Provider credentials and service
/// endpoints are never baseline; an operator opts into those by name through
/// `[execution.env].pass`.
pub const AGENT_SUBPROCESS_BASELINE_VARS: &[&str] = &[
    env_vars::HOME,
    env_vars::LANG,
    env_vars::LC_ALL,
    env_vars::LOGNAME,
    env_vars::PATH,
    env_vars::SHELL,
    env_vars::TERM,
    env_vars::TMPDIR,
    env_vars::TZ,
    env_vars::USER,
];

/// Explicit active-task binding a task-bound CLI dispatch stamps beside
/// `ORBIT_TASK_ID`.
pub const ACTIVE_TASK_ENV: &str = "ORBIT_ACTIVE_TASK_ID";

/// Spawner-neutral task name in the commit-telemetry contract a task-bound CLI
/// dispatch stamps.
pub const AGENT_TASK_ENV: &str = "AGENT_TASK";

/// Task-identity names CLI dispatch reserves. A provider receives them only
/// from a task-bound activity's own stamp: inherited values, `pass` entries
/// and crew `env` mappings of these names are cleared first, so an unbound or
/// bundled activity holds none.
pub const TASK_IDENTITY_ENV_VARS: &[&str] =
    &[env_vars::ORBIT_TASK_ID, ACTIVE_TASK_ENV, AGENT_TASK_ENV];

/// Exact managed binding, identity, activity policy and broker locator names
/// Codex must forward.
pub const MCP_MANAGED_BINDING_ENV_VARS: &[&str] = &[
    MCP_MANAGED_CONTEXT_ENV,
    MCP_MANAGED_RUN_ID_ENV,
    MCP_MANAGED_SESSION_ID_ENV,
    MCP_MANAGED_WORKSPACE_ENV,
    MCP_MANAGED_REGISTRY_ROOT_ENV,
    env_vars::ORBIT_AGENT_NAME,
    env_vars::ORBIT_AGENT_MODEL,
    env_vars::ORBIT_AGENT_CREW,
    env_vars::ORBIT_TASK_ACTOR_KIND,
    env_vars::ORBIT_ACTIVITY_TOOLS,
    ACTIVITY_TOOL_POLICY_ENV,
    ACTIVITY_TOOLS_DENY_ENV,
    ACTIVITY_NAME_ENV,
    ACTIVITY_DEADLINE_ENV,
    ACTIVITY_TIMEOUT_ENV,
    ACTIVITY_MCP_TOOLSETS_ENV,
    WAIT_DIRECTORY_ENV,
    env_vars::ORBIT_ACTIVITY_FS_PROFILE,
    env_vars::ORBIT_PROC_ALLOWED_PROGRAMS,
    env_vars::ORBIT_PROC_PROGRAM_POLICY,
    env_vars::ORBIT_PROC_DISALLOWED_PROGRAMS,
    PLUGIN_BROKER_ENV,
];

/// Exact envelope names a managed run exports or forwards into a child.
///
/// The provenance subset (`ORBIT_RUN_ID`, `ORBIT_MANAGED_RUN_CONTEXT`,
/// `ORBIT_AGENT_NAME`, `ORBIT_AGENT_MODEL`, `ORBIT_SESSION_ID`, `ORBIT_TASK_ID`,
/// `ORBIT_ACTIVE_TASK_ID`) is built in `orbit-engine` `context/env.rs`. The
/// remaining names are locators and activity bindings the CLI runner injects
/// (and that a parent process may already hold). Privilege-bearing names in the
/// same `ORBIT_` namespace are absent from this list on purpose.
const ORBIT_ENVELOPE_VARS: &[&str] = &[
    MCP_MANAGED_RUN_ID_ENV,
    MCP_MANAGED_CONTEXT_ENV,
    env_vars::ORBIT_AGENT_NAME,
    env_vars::ORBIT_AGENT_MODEL,
    env_vars::ORBIT_AGENT_CREW,
    MCP_MANAGED_SESSION_ID_ENV,
    env_vars::ORBIT_TASK_ID,
    ACTIVE_TASK_ENV,
    env_vars::ORBIT_ROOT,
    MCP_MANAGED_REGISTRY_ROOT_ENV,
    MCP_MANAGED_WORKSPACE_ENV,
    env_vars::ORBIT_WORKTREE_ROOT,
    "ORBIT_SCRATCH_DIR",
    env_vars::ORBIT_BIN,
    // A nested tool launched by an agent needs the same run-scoped broker;
    // the broker authenticates the sandbox peer and enforces the run policy.
    PLUGIN_BROKER_ENV,
    env_vars::ORBIT_STEP_INDEX,
    env_vars::ORBIT_TASK_ACTOR_KIND,
    env_vars::ORBIT_PROC_ALLOWED_PROGRAMS,
    env_vars::ORBIT_PROC_PROGRAM_POLICY,
    env_vars::ORBIT_PROC_DISALLOWED_PROGRAMS,
];

/// Envelope families admitted by prefix because the engine treats them as
/// groups (`ORBIT_ACTIVITY_ID` / `_TOOLS` / `_TOOL_POLICY` / `_TOOLS_DENY` /
/// `_NAME` / `_DEADLINE_UNIX_MS` / `_FS_PROFILE`).
const ORBIT_ENVELOPE_PREFIXES: &[&str] = &["ORBIT_ACTIVITY_"];

/// The variables either of which authenticates the `claude` CLI. A crew that
/// sets one through `[crews.<name>] env` has the other removed from its
/// agents, so exactly the credential the crew chose is present.
pub const CLAUDE_CREDENTIAL_ENV: [&str; 2] = ["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_API_KEY"];

/// The providers `execution.env.login_auth` may name: those whose CLI keeps
/// its own login (`claude login`, `codex login`), so an unset token variable
/// does not stop its agents authenticating.
pub const LOGIN_AUTH_PROVIDERS: [&str; 2] = ["claude", "codex"];

/// Provider credential names the global `execution.env.pass` lists and a
/// workspace's own config file leaves out of its effective list, so that no
/// agent there receives them through `pass`. It only explains: it admits
/// nothing. Names and the file's path, never values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedPassCredentials {
    /// The workspace's `config.toml`, with the home directory redacted.
    pub workspace_config: String,
    /// The dropped names, in the global list's order.
    pub names: Vec<String>,
}

impl DroppedPassCredentials {
    /// The part of the drop that concerns an agent of `provider` whose crew
    /// sets `crew_env`. `None` when the list drops none of the provider's
    /// credentials, or the crew supplies one itself.
    #[must_use]
    pub fn for_provider(&self, provider: &str, crew_env: &[CrewEnvVar]) -> Option<Self> {
        let credentials = provider_credential_names(provider);
        if crew_env
            .iter()
            .any(|entry| credentials.contains(&entry.name.as_str()))
        {
            return None;
        }
        let names: Vec<String> = self
            .names
            .iter()
            .filter(|name| credentials.contains(&name.as_str()))
            .cloned()
            .collect();
        (!names.is_empty()).then(|| Self {
            workspace_config: self.workspace_config.clone(),
            names,
        })
    }

    /// What happens to the names, as a sentence without a final period.
    #[must_use]
    pub fn cause(&self) -> String {
        format!(
            "the global config.toml passes {} in `execution.env.pass`, but this workspace's {} \
             leaves it out: a workspace config file never inherits the global list, so agents \
             here do not receive it",
            self.names.join(", "),
            self.workspace_config
        )
    }

    /// The key and file to edit.
    #[must_use]
    pub fn fix(&self) -> String {
        format!(
            "Add {} to `[execution.env] pass` in {}, restating every other name the workspace \
             needs there.",
            self.names.join(", "),
            self.workspace_config
        )
    }
}

fn is_orbit_envelope_name(name: &str) -> bool {
    ORBIT_ENVELOPE_VARS.contains(&name)
        || ORBIT_ENVELOPE_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

/// An `ORBIT_` name that is not part of the named envelope above.
///
/// `pass` and `extras` are name lists supplied by a caller (an operator's
/// `[execution.env] pass`, a plugin manifest's `env_pass`) rather than the
/// engine itself, so a privilege-bearing name such as `ORBIT_OPERATOR` or
/// `ORBIT_WORKSPACE_CLAIM_TOKEN` must never become admitted just because it
/// was named explicitly: the exclusion holds regardless of who is asking.
fn is_privilege_bearing_orbit_name(name: &str) -> bool {
    name.starts_with("ORBIT_") && !is_orbit_envelope_name(name)
}

/// Whether `name` says who a process is or acts for in Orbit's terms: any
/// `ORBIT_` name, envelope or privilege-bearing, and the reserved task
/// identity names ([`TASK_IDENTITY_ENV_VARS`]).
///
/// A host that runs a call for a managed run removes every such name from its
/// own environment and puts the run's in their place, so the call is decided
/// for the run and never for the host process.
pub fn is_orbit_identity_name(name: &str) -> bool {
    name.starts_with("ORBIT_") || TASK_IDENTITY_ENV_VARS.contains(&name)
}

/// The environment an allowlist-governed agent subprocess is launched with:
/// [`AGENT_SUBPROCESS_BASELINE_VARS`], the configured `pass` names, the
/// `extras` a provider declares it requires, and the named Orbit execution
/// envelope — each included only when the parent process actually holds it.
///
/// Names outside that set are absent from the result, so the caller can launch
/// the child from a cleared environment and get exactly this.
pub fn allowlisted_child_env(
    env: &crate::Env,
    pass: &[String],
    extras: &[&str],
) -> Vec<(String, String)> {
    allowlisted_child_env_from(env, &utf8_vars_owned(env), pass, extras)
}

/// Snapshot-driven form of [`allowlisted_child_env`].
///
/// Taking the parent environment as data is what makes the admission rule
/// testable: a test states the ambient environment it is reasoning about
/// instead of inheriting the developer's shell.
pub fn allowlisted_child_env_from(
    env: &crate::Env,
    parent: &[(String, String)],
    pass: &[String],
    extras: &[&str],
) -> Vec<(String, String)> {
    let admitted: BTreeSet<&str> = AGENT_SUBPROCESS_BASELINE_VARS
        .iter()
        .copied()
        .chain(
            pass.iter()
                .map(String::as_str)
                .filter(|name| !is_privilege_bearing_orbit_name(name)),
        )
        .chain(
            extras
                .iter()
                .copied()
                .filter(|name| !is_privilege_bearing_orbit_name(name)),
        )
        .collect();
    let mut child: BTreeMap<String, String> = parent
        .iter()
        .filter(|(name, _)| admitted.contains(name.as_str()) || is_orbit_envelope_name(name))
        .cloned()
        .collect();
    backfill_login_identity(env, &mut child);
    child.into_iter().collect()
}

/// The `pass` names that would reach no child because the parent environment
/// holds no non-empty value for them, in first-listed order.
///
/// Only names [`allowlisted_child_env_from`] could admit are reported: a
/// privilege-bearing `ORBIT_` name is never admitted whatever the parent
/// holds, so reporting it as missing would mislead. Names are returned,
/// never values.
pub fn unset_pass_names_from(parent: &[(String, String)], pass: &[String]) -> Vec<String> {
    let mut unset: Vec<String> = Vec::new();
    for name in pass {
        let held = parent
            .iter()
            .any(|(key, value)| key == name && !value.is_empty());
        if !held && !is_privilege_bearing_orbit_name(name) && !unset.contains(name) {
            unset.push(name.clone());
        }
    }
    unset
}

/// The environment variables that authenticate `provider` instead of its
/// saved login; empty for a provider outside [`LOGIN_AUTH_PROVIDERS`]. Names
/// only: no credential is read to decide anything.
pub fn login_auth_credential_names(provider: &str) -> &'static [&'static str] {
    match provider {
        "claude" => &CLAUDE_CREDENTIAL_ENV,
        "codex" => &["CODEX_API_KEY"],
        _ => &[],
    }
}

/// The environment variables that can authenticate `provider`'s CLI: its
/// [`login_auth_credential_names`], or the token names a provider without a
/// declarable login reads. Empty for a provider Orbit knows none for. Names
/// only.
pub fn provider_credential_names(provider: &str) -> &'static [&'static str] {
    match Provider::parse(provider) {
        Ok(Provider::Copilot) => &["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"],
        Ok(Provider::Gemini | Provider::Antigravity) => &["GEMINI_API_KEY"],
        Ok(Provider::Muse) => &["META_API_KEY"],
        Ok(known) => login_auth_credential_names(known.as_str()),
        Err(_) => &[],
    }
}

/// Overlay one crew's `[crews.<name>] env` entries on a composed child
/// environment, taking values from `parent` or, for a `file:` source, from the
/// file itself.
///
/// Each entry's `name` replaces whatever `child` held for it (crew env wins
/// over `pass`) with `parent`'s non-empty value of its source variable, or
/// the trimmed contents of its source file (read now, owner-only, see
/// [`read_secret_file`]), or is removed when there is none: a crew whose
/// credential is unset never falls back to the shared one. A mapped source
/// variable is not forwarded under its own name to this crew. When the crew
/// sets a Claude credential ([`CLAUDE_CREDENTIAL_ENV`]), the other one is
/// removed. Privilege-bearing `ORBIT_*` names are never admitted, whoever
/// asks.
pub fn apply_crew_env_from(
    env: &crate::Env,
    child: &mut Vec<(String, String)>,
    parent: &[(String, String)],
    crew_env: &[CrewEnvVar],
) {
    let entries: Vec<&CrewEnvVar> = crew_env
        .iter()
        .filter(|entry| {
            !is_privilege_bearing_orbit_name(&entry.name)
                && entry
                    .source
                    .variable()
                    .is_none_or(|source| !is_privilege_bearing_orbit_name(source))
        })
        .collect();
    if entries.is_empty() {
        return;
    }
    let targets: BTreeSet<&str> = entries.iter().map(|entry| entry.name.as_str()).collect();
    let mut removed: BTreeSet<&str> = targets.clone();
    removed.extend(
        entries
            .iter()
            .filter(|entry| entry.is_mapped())
            .filter_map(|entry| entry.source.variable()),
    );
    if CLAUDE_CREDENTIAL_ENV
        .iter()
        .any(|name| targets.contains(name))
    {
        removed.extend(CLAUDE_CREDENTIAL_ENV);
    }
    child.retain(|(key, _)| !removed.contains(key.as_str()));
    for entry in entries {
        if let Some(value) = crew_env_value(env, parent, entry) {
            child.push((entry.name.clone(), value));
        }
    }
}

/// The value one crew `env` entry resolves to: `parent`'s non-empty value of
/// its source variable, or the contents of its source file. `None` when there
/// is none.
fn crew_env_value(
    env: &crate::Env,
    parent: &[(String, String)],
    entry: &CrewEnvVar,
) -> Option<String> {
    match &entry.source {
        CrewEnvSource::Variable(source) => parent
            .iter()
            .rev()
            .find(|(key, value)| key == source && !value.is_empty())
            .map(|(_, value)| value.clone()),
        CrewEnvSource::File(path) => read_secret_file(env, path).ok(),
    }
}

/// The crew `env` entries that resolve to no value: a source variable
/// `parent` holds no non-empty value for, or a source file that is missing,
/// empty or refused. In listed order. Names and paths only, never values.
pub fn unset_crew_env_from(
    env: &crate::Env,
    parent: &[(String, String)],
    crew_env: &[CrewEnvVar],
) -> Vec<CrewEnvVar> {
    crew_env
        .iter()
        .filter(|entry| crew_env_value(env, parent, entry).is_none())
        .cloned()
        .collect()
}

/// Why a file-backed crew `env` entry resolves to no value, for a warning that
/// names the file's state. `None` for a variable source or a usable file.
pub fn crew_env_file_problem(env: &crate::Env, entry: &CrewEnvVar) -> Option<String> {
    let path = entry.source.file()?;
    read_secret_file(env, path)
        .err()
        .map(|error| error.to_string())
}

/// Full inheritance of an explicit parent snapshot.
///
/// Every ambient name is forwarded, credentials included, except
/// privilege-bearing `ORBIT_*` names: any `ORBIT_*` name outside the named
/// execution envelope, such as `ORBIT_OPERATOR` and
/// `ORBIT_WORKSPACE_CLAIM_TOKEN`. That is the same exclusion
/// [`allowlisted_child_env_from`] applies when a pass list names one.
pub fn inherited_child_env_from(parent: &[(String, String)]) -> Vec<(String, String)> {
    parent
        .iter()
        .filter(|(name, _)| !is_privilege_bearing_orbit_name(name))
        .cloned()
        .collect()
}

/// The value a child given `pairs` sees for `name`: the last entry's, which is
/// what `Command::envs` hands it. An empty value is returned as is.
pub fn env_pair<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    pairs
        .iter()
        .rev()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// Set `name` to `value` in a child's environment pairs, leaving one entry of
/// that name: the first is rewritten in place and later ones are dropped, or
/// the pair is appended when `name` is absent.
pub fn upsert_env(pairs: &mut Vec<(String, String)>, name: &str, value: String) {
    let mut value = Some(value);
    pairs.retain_mut(|(key, held)| {
        if key != name {
            return true;
        }
        value.take().map(|value| *held = value).is_some()
    });
    if let Some(value) = value {
        pairs.push((name.to_string(), value));
    }
}

fn utf8_vars_owned(env: &crate::Env) -> Vec<(String, String)> {
    env.utf8_vars()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect()
}

/// Ensure a child environment carries a login identity (`USER` / `LOGNAME`).
///
/// A provider CLI such as `claude` reads `USER` to locate its per-user
/// credential store (macOS Keychain account). When Orbit's executor is started
/// without a login environment — e.g. a detached pipeline worker that did not
/// inherit a login shell's variables — those names are absent or empty and the
/// spawned provider fails to authenticate (HTTP 401) even though valid
/// credentials exist. Backfill the real OS login name resolved from the current
/// uid so the child always has a correct identity; an already-present, non-empty
/// value is never overwritten. [ORB-00409]
// pub(crate) for sibling-layout tests in security/tests/child_env.rs.
pub(crate) fn backfill_login_identity(env: &crate::Env, vars: &mut BTreeMap<String, String>) {
    let missing = |vars: &BTreeMap<String, String>, key: &str| {
        vars.get(key).is_none_or(|value| value.is_empty())
    };
    let need_user = missing(vars, env_vars::USER);
    let need_logname = missing(vars, env_vars::LOGNAME);
    if !need_user && !need_logname {
        return;
    }
    let Some(login) = os_login_name(env) else {
        // Cannot resolve a login name; leave the environment untouched rather
        // than inject a placeholder that would itself fail credential lookup.
        return;
    };
    if need_user {
        vars.insert(env_vars::USER.to_string(), login.clone());
    }
    if need_logname {
        vars.insert(env_vars::LOGNAME.to_string(), login);
    }
}

/// Resolve the current process's OS login name.
///
/// On Unix this is the `pw_name` for the real uid via the reentrant
/// `getpwuid_r`, which (unlike `$USER`) does not depend on the ambient
/// environment. Returns `None` when no passwd entry exists or the lookup
/// fails. Also the fallback for the operator crew name `orbit init` offers.
#[cfg(unix)]
pub fn os_login_name(_env: &crate::Env) -> Option<String> {
    use std::ffi::CStr;

    // SAFETY: getuid cannot fail. getpwuid_r writes into caller-owned buffers
    // (`pwd` and `buf`); we only read `pw_name` after a success (rc == 0) with a
    // non-null `result`, and copy it out before either buffer is dropped.
    let uid = unsafe { libc::getuid() };
    let mut buf = vec![0 as libc::c_char; 1024];
    loop {
        let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc =
            unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut result) };
        if rc == 0 {
            if result.is_null() || pwd.pw_name.is_null() {
                return None;
            }
            let name = unsafe { CStr::from_ptr(pwd.pw_name) };
            return name
                .to_str()
                .ok()
                .map(str::to_owned)
                .filter(|name| !name.is_empty());
        }
        // ERANGE: buffer too small. Grow and retry up to a sane ceiling.
        if rc == libc::ERANGE && buf.len() < (1 << 20) {
            buf.resize(buf.len() * 2, 0);
            continue;
        }
        return None;
    }
}

/// Non-Unix fallback: derive the login name from `USERNAME` if present.
#[cfg(not(unix))]
pub fn os_login_name(_env: &crate::Env) -> Option<String> {
    _env.username()
        .and_then(std::ffi::OsStr::to_str)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
}

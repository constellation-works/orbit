use orbit_common::OrbitError;
use orbit_common::env_vars;
use orbit_types::identity::{
    Crew, is_env_var_name, resolve_crew, validate_machine_id, validate_machine_name,
    validate_stored_task_prefix,
};
use orbit_types::workflow::{
    CommitEmails, ConventionTemplate, PrBodyTemplateSource, Provider, TemplateSurface,
};
use std::collections::{BTreeMap, BTreeSet};

use super::primitive::{
    declared_integer_bounds, resolve_bounded_range, resolve_optional_non_empty,
    resolve_optional_non_empty_raw, resolve_validated_optional,
};
use crate::memory_limit::MemoryLimit;
use crate::registry::{CONSTELLATION_DEFAULT_PROVIDER_ENV, DEFAULT_WORKFLOW_CREW};

/// Built-in `workflow.purpose_crews.final_recovery`: the strongest reasoning crews, so
/// the last automated look at a failed task is the most capable one.
pub(crate) const DEFAULT_FINAL_RECOVERY_CREWS: &[&str] = &["sol:100", "opus:20"];

/// Default `retention.audit_days`.
pub(in crate::registry::settings) const DEFAULT_RETENTION_DAYS: u32 = 60;

/// Default `machine.worker_memory_high`: throttle one run well before it can
/// crowd out the host (2026-09-23 OOM outage, ORB-12903).
pub(in crate::registry::settings) const DEFAULT_WORKER_MEMORY_HIGH: MemoryLimit =
    MemoryLimit::Percent(40);

/// Default `machine.worker_memory_max`: one runaway run keeps at most half of
/// physical RAM, leaving the rest for the host and sibling runs.
pub(in crate::registry::settings) const DEFAULT_WORKER_MEMORY_MAX: MemoryLimit =
    MemoryLimit::Percent(50);

const DEFAULT_WORKER_TASKS_MAX: u32 = 4096;

/// Default `workflow.mid_run_steering.max_rounds`.
const DEFAULT_MID_RUN_STEERING_MAX_ROUNDS: u8 = 2;

pub(in crate::registry::settings) fn resolve_retention_days(
    raw: Option<u32>,
    key: &str,
    default: u32,
) -> Result<u32, OrbitError> {
    let (min, _) = declared_integer_bounds(key)?;
    match raw {
        Some(value) if key == "retention.runs_days" && u64::from(value) < min => {
            // Older releases recommended 14 days. Keep those persisted
            // files loadable so operators can repair them through config set.
            // ConfigStore refuses new writes below the floor separately.
            let effective_days = u32::try_from(min).unwrap_or(u32::MAX);
            tracing::warn!(
                key,
                stored_days = value,
                effective_days,
                "stored run retention is below the supported minimum; using {effective_days} days; \
                 persist the correction with orbit config set retention.runs_days {effective_days} \
                 (add --global for the global config)"
            );
            Ok(effective_days)
        }
        _ => resolve_bounded_range(raw, default, key),
    }
}

/// Admit a systemd memory size through [`MemoryLimit::parse`].
///
/// The value later becomes one `systemd-run --property=` argument, so
/// anything outside the grammar is refused here instead of failing every
/// worker launch.
pub(in crate::registry::settings) fn resolve_memory_limit(
    raw: Option<String>,
    default: MemoryLimit,
    key: &str,
) -> Result<MemoryLimit, OrbitError> {
    let Some(value) = raw else {
        return Ok(default);
    };
    MemoryLimit::parse(&value).ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "{key} has invalid value '{}'; expected a size such as 8G or 512M, \
             a percentage of physical memory such as 50%, or infinity",
            value.trim()
        ))
    })
}

pub(in crate::registry::settings) fn resolve_worker_tasks_max(
    raw: Option<u32>,
) -> Result<u32, OrbitError> {
    resolve_bounded_range(raw, DEFAULT_WORKER_TASKS_MAX, "machine.worker_tasks_max")
}

/// Admit `machine.labels`: opaque capability labels, normalized the way a
/// task's `requires_labels` are, so the two compare exactly.
pub(in crate::registry::settings) fn resolve_machine_labels(
    raw: Option<Vec<String>>,
) -> Result<Vec<String>, OrbitError> {
    orbit_types::task::normalize_host_labels(raw.unwrap_or_default(), "machine.labels")
        .map_err(|error| OrbitError::InvalidInput(error.to_string()))
}

/// Each steering round re-dispatches an agent step, so the key's declared
/// maximum bounds how many a run may spend before it holds instead.
pub(in crate::registry::settings) fn resolve_mid_run_steering_max_rounds(
    raw: Option<u8>,
) -> Result<u8, OrbitError> {
    resolve_bounded_range(
        raw,
        DEFAULT_MID_RUN_STEERING_MAX_ROUNDS,
        "workflow.mid_run_steering.max_rounds",
    )
}

pub(in crate::registry::settings) fn resolve_machine_id(
    raw: Option<String>,
) -> Result<Option<String>, OrbitError> {
    resolve_validated_optional(raw, "machine.id", |value| {
        validate_machine_id(value)
            .map_err(|error| OrbitError::InvalidInput(format!("machine.id is invalid: {error}")))
    })
}

pub(in crate::registry::settings) fn resolve_machine_name(
    raw: Option<String>,
) -> Result<Option<String>, OrbitError> {
    resolve_validated_optional(raw, "machine.name", |value| {
        validate_machine_name(value)
            .map_err(|error| OrbitError::InvalidInput(format!("machine.name is invalid: {error}")))
    })
}

pub(in crate::registry::settings) fn resolve_task_prefix(
    raw: Option<String>,
) -> Result<Option<String>, OrbitError> {
    resolve_validated_optional(raw, "machine.task_prefix", |value| {
        validate_stored_task_prefix(value).map_err(|error| {
            OrbitError::InvalidInput(format!("machine.task_prefix is invalid: {error}"))
        })
    })
}

pub(in crate::registry::settings) fn resolve_default_crew(
    configured: Option<String>,
    crews: &BTreeMap<String, Crew>,
    env_default: Option<&str>,
    require_selection: bool,
) -> Result<Option<String>, OrbitError> {
    let selected = if let Some(configured) = configured.filter(|value| !value.trim().is_empty()) {
        Some(configured)
    } else if let Some(raw_env) = env_default.filter(|value| !value.trim().is_empty()) {
        let provider = Provider::parse(raw_env).map_err(|error| {
            OrbitError::InvalidInput(format!(
                "{CONSTELLATION_DEFAULT_PROVIDER_ENV} has invalid value: {error}"
            ))
        })?;
        let preferred = match provider.as_str() {
            "claude" => "opus",
            "codex" => "sol",
            "antigravity" => "neon",
            "muse" => "muse-ember",
            provider => provider,
        };
        Some(if crews.contains_key(preferred) {
            preferred.to_string()
        } else {
            provider.as_str().to_string()
        })
    } else {
        None
    };
    if let Some(selected) = selected {
        resolve_crew(&selected, crews)?;
        return Ok(Some(selected));
    }
    if crews.contains_key(DEFAULT_WORKFLOW_CREW) {
        return Ok(Some(DEFAULT_WORKFLOW_CREW.to_string()));
    }
    if crews.is_empty() || !require_selection {
        return Ok(None);
    }
    // Quote each name: a crew name may itself contain a comma
    // (`[crews."alpha, beta"]`), which a bare comma join would split into
    // two apparent crews.
    let choices = crews
        .keys()
        .map(|name| format!("{name:?}"))
        .collect::<Vec<_>>()
        .join(", ");
    Err(OrbitError::InvalidInput(format!(
        "[workflow].default_crew must be set when defining [crews.*]; choose one of: {choices}"
    )))
}

pub(in crate::registry::settings) fn default_pass_list() -> Vec<String> {
    #[allow(unused_mut)]
    let mut vars = vec![
        env_vars::HOME,
        env_vars::PATH,
        env_vars::CODEX_HOME,
        env_vars::TMPDIR,
        env_vars::USER,
    ];
    #[cfg(target_os = "macos")]
    vars.push("__CF_USER_TEXT_ENCODING");
    vars.into_iter().map(ToString::to_string).collect()
}

pub(in crate::registry::settings) fn normalize_pass_list(
    pass: Vec<String>,
) -> Result<Vec<String>, OrbitError> {
    let mut normalized = BTreeSet::new();
    for entry in pass {
        let value = entry.trim();
        if !is_env_var_name(value) {
            return Err(OrbitError::InvalidInput(format!(
                "execution.env.pass contains invalid variable name '{value}'"
            )));
        }
        normalized.insert(value.to_string());
    }
    Ok(normalized.into_iter().collect())
}

/// `execution.env.login_auth`: lowercase, sorted, deduplicated provider names,
/// each one a provider whose CLI keeps a login.
pub(in crate::registry::settings) fn normalize_login_auth(
    raw: Vec<String>,
) -> Result<Vec<String>, OrbitError> {
    let mut providers = BTreeSet::new();
    for entry in raw {
        let provider = entry.trim().to_ascii_lowercase();
        if !orbit_common::security::child_env::LOGIN_AUTH_PROVIDERS.contains(&provider.as_str()) {
            return Err(OrbitError::InvalidInput(format!(
                "execution.env.login_auth contains unsupported provider '{}'; expected one of: {}",
                entry.trim(),
                orbit_common::security::child_env::LOGIN_AUTH_PROVIDERS.join(", ")
            )));
        }
        providers.insert(provider);
    }
    Ok(providers.into_iter().collect())
}

/// Admit output locators without allowing them to replace execution identity.
pub(in crate::registry::settings) fn resolve_build_output_env(
    raw: Option<Vec<String>>,
) -> Result<Vec<String>, OrbitError> {
    let mut names = BTreeSet::new();
    for raw in raw.unwrap_or_default() {
        let name = raw.trim();
        let valid = is_env_var_name(name);
        let identity = name.to_ascii_uppercase();
        let reserved = identity.starts_with("ORBIT_")
            || matches!(
                identity.as_str(),
                env_vars::PATH
                    | env_vars::HOME
                    | env_vars::USER
                    | env_vars::LOGNAME
                    | env_vars::SHELL
                    | env_vars::TMPDIR
                    | "TMP"
                    | "TEMP"
                    | "PWD"
                    | "OLDPWD"
            );
        if !valid || reserved {
            return Err(OrbitError::InvalidInput(format!(
                "workflow.validation_env.build_output_env contains invalid or reserved output variable '{name}'"
            )));
        }
        names.insert(name.to_string());
    }
    Ok(names.into_iter().collect())
}

fn convention_error(error: orbit_types::workflow::ConventionTemplateError) -> OrbitError {
    OrbitError::InvalidInput(error.to_string())
}

/// Admit an optional `{{ }}` text template (`pr.title_template`,
/// `commit.body_template`), refusing an unknown placeholder by name.
pub(in crate::registry::settings) fn resolve_text_template(
    raw: Option<String>,
    key: &str,
) -> Result<Option<String>, OrbitError> {
    let Some(raw) = resolve_optional_non_empty_raw(raw, key)? else {
        return Ok(None);
    };
    ConventionTemplate::parse(key, &raw, TemplateSurface::Text).map_err(convention_error)?;
    Ok(Some(raw))
}

/// Admit `commit.subject_template`, which must carry `[{{task_id}}]`.
pub(in crate::registry::settings) fn resolve_commit_subject_template(
    raw: Option<String>,
    key: &str,
) -> Result<Option<String>, OrbitError> {
    resolve_validated_optional(raw, key, |value| {
        ConventionTemplate::parse_commit_subject(key, value).map_err(convention_error)
    })
}

/// Admit an optional `[commit]` role email address (`commit.implementer_email`,
/// `commit.reviewer_email`, `commit.recovery_email`, `commit.committer_email`).
///
/// Validates the raw string before trimming so control characters such as
/// trailing newlines or tabs are rejected rather than stripped.
pub(in crate::registry::settings) fn resolve_commit_email(
    raw: Option<String>,
    key: &str,
) -> Result<Option<String>, OrbitError> {
    raw.map(|value| CommitEmails::parse_email(key, &value).map_err(convention_error))
        .transpose()
}

/// Admit `branch.name_template`, which must carry `{{task_id}}` and
/// `{{hash}}`.
pub(in crate::registry::settings) fn resolve_branch_template(
    raw: Option<String>,
    key: &str,
) -> Result<Option<String>, OrbitError> {
    resolve_validated_optional(raw, key, |value| {
        ConventionTemplate::parse_branch(key, value).map_err(convention_error)
    })
}

/// Admit `pr.body_template`: `"repo"` or a repository-relative path.
pub(in crate::registry::settings) fn resolve_pr_body_template(
    raw: Option<String>,
    key: &str,
) -> Result<Option<String>, OrbitError> {
    resolve_validated_optional(raw, key, |value| {
        PrBodyTemplateSource::parse(key, value).map_err(convention_error)
    })
}

/// Trimmed, non-empty entries in first-seen order without duplicates.
/// `machine.mcp.toolsets`: every entry names a toolset (or `all`). The
/// retired `agent-invoke` entry is ignored with a warning so hosts that
/// opted in before its removal keep resolving.
pub(in crate::registry::settings) fn resolve_mcp_toolsets(
    raw: Option<Vec<String>>,
) -> Result<Vec<String>, OrbitError> {
    let names = raw.unwrap_or_default();
    orbit_types::tool::McpToolsetSelection::from_names(names.iter().map(String::as_str))
        .map_err(|error| OrbitError::InvalidInput(format!("machine.mcp.toolsets: {error}")))?;
    let mut kept = Vec::new();
    for name in &names {
        let trimmed = name.trim();
        if orbit_types::tool::McpToolset::is_retired_toolset_name(trimmed) {
            tracing::warn!(
                key = "machine.mcp.toolsets",
                value = trimmed,
                note = orbit_types::tool::McpToolset::RETIRED_AGENT_INVOKE_NOTE,
                "machine.mcp.toolsets entry 'agent-invoke' was removed and is ignored; remove it from config.toml",
            );
            continue;
        }
        kept.push(trimmed.to_string());
    }
    Ok(kept)
}

/// `machine.web.trusted_hosts`: lowercase DNS names in first-seen order
/// without duplicates. A scheme, port, path, IP literal or loopback name is
/// refused: loopback Hosts already have their own gate, and the dashboard
/// matches a trusted Host only on its default HTTPS port.
pub(in crate::registry::settings) fn resolve_web_trusted_hosts(
    raw: Option<Vec<String>>,
) -> Result<Vec<String>, OrbitError> {
    const KEY: &str = "machine.web.trusted_hosts";
    let mut hosts: Vec<String> = Vec::new();
    for entry in raw.unwrap_or_default() {
        let host = entry.trim().to_ascii_lowercase();
        let valid_label = |label: &str| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        };
        let dns_name = !host.is_empty() && host.len() <= 253 && host.split('.').all(valid_label);
        if !dns_name || host.parse::<std::net::IpAddr>().is_ok() || host == "localhost" {
            return Err(OrbitError::InvalidInput(format!(
                "{KEY} has invalid entry '{}'; expected a DNS name without scheme or port, \
                 such as node.tailnet.ts.net, that is not an IP address or localhost",
                entry.trim()
            )));
        }
        if !hosts.contains(&host) {
            hosts.push(host);
        }
    }
    Ok(hosts)
}

/// `machine.web.trusted_logins`: trimmed login names in first-seen order
/// without duplicates, compared exactly against `Tailscale-User-Login`.
pub(in crate::registry::settings) fn resolve_web_trusted_logins(
    raw: Option<Vec<String>>,
) -> Result<Vec<String>, OrbitError> {
    const KEY: &str = "machine.web.trusted_logins";
    let mut logins: Vec<String> = Vec::new();
    for entry in raw.unwrap_or_default() {
        let login = entry.trim();
        if login.is_empty() || login.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return Err(OrbitError::InvalidInput(format!(
                "{KEY} has invalid entry '{}'; expected a Tailscale login name such as user@example.com",
                login.escape_debug()
            )));
        }
        if !logins.iter().any(|kept| kept == login) {
            logins.push(login.to_string());
        }
    }
    Ok(logins)
}

/// `machine.web.public_url`: a normalized HTTP or HTTPS origin that readers
/// can use to open dashboard links.
pub(in crate::registry::settings) fn resolve_web_public_url(
    raw: Option<String>,
) -> Result<Option<String>, OrbitError> {
    const KEY: &str = "machine.web.public_url";
    let Some(value) = resolve_optional_non_empty(raw, KEY)? else {
        return Ok(None);
    };
    let parsed = url::Url::parse(&value).map_err(|_| {
        OrbitError::InvalidInput(format!(
            "{KEY} must be an http or https origin without a path, query, or fragment; \
             for example https://node.tailnet.ts.net"
        ))
    })?;
    let authority = parsed
        .as_str()
        .split_once("://")
        .map(|(_, remainder)| remainder.split('/').next().unwrap_or_default())
        .unwrap_or_default();
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host_str().is_none()
        || authority.contains('@')
        || parsed.path() != "/"
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err(OrbitError::InvalidInput(format!(
            "{KEY} must be an http or https origin without a path, query, or fragment; \
             for example https://node.tailnet.ts.net"
        )));
    }
    Ok(Some(parsed.origin().ascii_serialization()))
}

/// `machine.mcp.role`: unset, or one role name.
pub(in crate::registry::settings) fn resolve_mcp_role(
    raw: Option<String>,
) -> Result<Option<orbit_types::tool::McpRole>, OrbitError> {
    let Some(raw) = resolve_optional_non_empty(raw, "machine.mcp.role")? else {
        return Ok(None);
    };
    let role = raw
        .parse::<orbit_types::tool::McpRole>()
        .map_err(|error| OrbitError::InvalidInput(format!("machine.mcp.role: {error}")))?;
    Ok(Some(role))
}

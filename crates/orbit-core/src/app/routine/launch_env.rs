//! Name-only launch-environment readiness diagnostics for `orbit clock status`.
//!
//! Evaluates whether unattended `orbit clock tick` runs will receive every
//! operator-configured `execution.env.pass` variable (excluding built-in
//! defaults and providers declared in `execution.env.login_auth`) and every
//! enabled routed crew's variable `env` source — from `~/.orbit/clock.env` or
//! the clock service's actual launch environment.
//!
//! The calling process's interactive environment is never treated as evidence
//! about the service launch context, and no secret value is ever retained,
//! formatted, or returned. Scheduler unit state (`enabled`, `running`,
//! `schedulable`, `health_issue`) stays separate and untouched.

use orbit_common::Env;
use orbit_common::security::operator_env::{
    CLOCK_ENV_FILE_NAME, ClockEnvFileState, clock_env_file_path, inspect_clock_env_file,
};
use orbit_config::{
    ConfigRoots, PRE_LANDING_REVIEW_CREW_KEY, REVIEW_CREW_KEY, ResolvedConfig, canonical_crew_pool,
    type_complexity_crews_key,
};
use orbit_runtime::host::service_environment::{
    ServiceLaunchEnv, observe_clock_service_launch_env,
};
use orbit_types::workflow::{CrewPurpose, FINAL_RECOVERY_CREWS_CONFIG_KEY};
use std::collections::BTreeSet;
use std::path::Path;

/// Overall launch-environment readiness for unattended clock ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockLaunchReadinessState {
    /// Required configured launch env vars are supplied (or none are required)
    /// and `clock.env` is not refused or unreadable.
    Ready,
    /// At least one required launch env var is verified absent from both
    /// `clock.env` and the observed service launch environment, or `clock.env`
    /// is unreadable/refused.
    Degraded,
    /// At least one required launch env var is not in `clock.env` and the
    /// service launch environment (or `clock.env` / configuration) could not be
    /// verified.
    Unknown,
}

impl ClockLaunchReadinessState {
    /// Stable wire token: `"ready"`, `"degraded"`, or `"unknown"`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Degraded => "degraded",
            Self::Unknown => "unknown",
        }
    }
}

/// Name-only state of `~/.orbit/clock.env`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockEnvDiagnostics {
    /// Path to `clock.env` under the global Orbit root.
    pub path: String,
    /// `"present"`, `"empty"`, `"missing"`, `"hidden"`, or `"unreadable"`.
    pub status: &'static str,
    /// Configured variable names present with non-empty values in `clock.env`.
    pub present_names: Vec<String>,
    /// Non-secret explanation when `status` is `"unreadable"`.
    pub error: Option<String>,
}

/// Name-only state of the clock service's actual launch environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceLaunchEnvDiagnostics {
    /// `"systemd_live"`, `"systemd_manager"`, `"launchd"`, `"hidden"`, or `"unavailable"`.
    pub source: &'static str,
    /// True when the service launch environment was actually observed.
    pub observed: bool,
    /// Configured variable names present with non-empty values in the service env.
    pub present_names: Vec<String>,
    /// Non-secret explanation when `observed` is false.
    pub note: Option<String>,
}

/// Name-only launch-environment readiness report for `orbit clock status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockLaunchReadiness {
    /// Overall launch-env readiness classification.
    pub status: ClockLaunchReadinessState,
    /// Configured/routed variable names checked against the launch context.
    pub checked_env_vars: Vec<String>,
    /// Required variable names verified absent from both `clock.env` and the
    /// observed service launch environment.
    pub missing_env_vars: Vec<String>,
    /// Required variable names that could not be verified because `clock.env`
    /// or the service launch environment could not be observed.
    pub unverified_env_vars: Vec<String>,
    /// Providers explicitly declared in `execution.env.login_auth`.
    pub login_auth_providers: Vec<String>,
    /// Inspection result for `~/.orbit/clock.env`.
    pub clock_env: ClockEnvDiagnostics,
    /// Observation result for the native clock service launch environment.
    pub service_env: ServiceLaunchEnvDiagnostics,
    /// Concise summary when `status` is not `Ready`.
    pub summary: Option<String>,
}

/// Evaluate launch-environment readiness for `global_root` using the clock
/// service's actual launch context.
///
/// When `config_roots` is empty, only the global root is inspected (matching
/// hosts with no registered workspaces yet). Otherwise each supplied root is
/// evaluated independently so workspace `execution.env.login_auth` and
/// replace-only `execution.env.pass` settings take effect exactly as they do
/// during `orbit clock tick`.
pub fn clock_launch_readiness(
    global_root: &Path,
    config_roots: &[ConfigRoots],
    env: &Env,
) -> ClockLaunchReadiness {
    let service_env = observe_clock_service_launch_env(global_root, env);
    evaluate_clock_launch_readiness(global_root, config_roots, env, &service_env)
}

/// Pure evaluation over an observed [`ServiceLaunchEnv`].
fn evaluate_clock_launch_readiness(
    global_root: &Path,
    config_roots: &[ConfigRoots],
    env: &Env,
    service_env: &ServiceLaunchEnv,
) -> ClockLaunchReadiness {
    let fallback_roots = [ConfigRoots::global_only(global_root)];
    let roots_to_check = if config_roots.is_empty() {
        &fallback_roots[..]
    } else {
        config_roots
    };

    let mut required_vars = BTreeSet::new();
    let mut login_auth_providers = BTreeSet::new();
    let mut config_errors = Vec::new();
    let empty_env = Env::default();

    for roots in roots_to_check {
        let config = match ResolvedConfig::load(env, roots) {
            Ok(config) => config,
            Err(error) => {
                config_errors.push(format!(
                    "config could not be loaded for {}: {error}",
                    roots.workspace().display()
                ));
                continue;
            }
        };
        login_auth_providers.extend(config.execution_env.login_auth_providers().iter().cloned());
        // Evaluate `execution.env.pass` against an empty parent environment so
        // the calling shell never masks a missing service-launch variable.
        // Built-in defaults, platform template defaults, privilege-bearing
        // `ORBIT_*` names, and `execution.env.login_auth` providers are all
        // excluded by `unset_pass_names()`.
        required_vars.extend(
            config
                .execution_env
                .clone()
                .with_parent_env(&empty_env)
                .unset_pass_names(),
        );
        match routed_crew_names(&config) {
            Ok(crew_names) => {
                for crew in crew_names
                    .iter()
                    .filter_map(|name| orbit_types::identity::find_crew(name, &config.crews))
                {
                    for entry in &crew.env {
                        if let Some(source) = entry.source.variable() {
                            required_vars.insert(source.to_string());
                        }
                    }
                }
            }
            Err(error) => config_errors.push(error),
        }
    }

    let checked_env_vars: Vec<String> = required_vars.iter().cloned().collect();
    let env_path = clock_env_file_path(global_root).display().to_string();
    let clock_state = inspect_clock_env_file(global_root, &checked_env_vars);
    let clock_env = match &clock_state {
        ClockEnvFileState::Missing => ClockEnvDiagnostics {
            path: env_path,
            status: "missing",
            present_names: Vec::new(),
            error: None,
        },
        ClockEnvFileState::Hidden => ClockEnvDiagnostics {
            path: env_path,
            status: "hidden",
            present_names: Vec::new(),
            error: None,
        },
        ClockEnvFileState::Empty => ClockEnvDiagnostics {
            path: env_path,
            status: "empty",
            present_names: Vec::new(),
            error: None,
        },
        ClockEnvFileState::Present { matched_names } => ClockEnvDiagnostics {
            path: env_path,
            status: "present",
            present_names: matched_names.clone(),
            error: None,
        },
        ClockEnvFileState::Unreadable { reason } => ClockEnvDiagnostics {
            path: env_path,
            status: "unreadable",
            present_names: Vec::new(),
            error: Some(reason.clone()),
        },
    };
    let clock_held: BTreeSet<&str> = clock_env.present_names.iter().map(String::as_str).collect();
    let service_present_names: Vec<String> = checked_env_vars
        .iter()
        .filter(|name| service_env.held_names.contains(*name))
        .cloned()
        .collect();
    let service_held: BTreeSet<&str> = service_present_names.iter().map(String::as_str).collect();

    let mut missing_env_vars = Vec::new();
    let mut unverified_env_vars = Vec::new();
    for name in &checked_env_vars {
        if clock_held.contains(name.as_str()) || service_held.contains(name.as_str()) {
            continue;
        }
        if service_env.observed
            && !matches!(
                clock_state,
                ClockEnvFileState::Hidden | ClockEnvFileState::Unreadable { .. }
            )
        {
            missing_env_vars.push(name.clone());
        } else {
            unverified_env_vars.push(name.clone());
        }
    }

    let mut reasons = Vec::new();
    let mut degraded = false;
    let mut unknown = false;

    if let ClockEnvFileState::Unreadable { reason } = &clock_state {
        degraded = true;
        reasons.push(format!("{CLOCK_ENV_FILE_NAME} is unusable: {reason}"));
    }
    if !missing_env_vars.is_empty() {
        degraded = true;
        reasons.push(format!(
            "missing configured launch env vars: {} ({CLOCK_ENV_FILE_NAME} is {}; absent from {} launch environment)",
            missing_env_vars.join(", "),
            clock_env.status,
            service_env.source,
        ));
    }
    if !unverified_env_vars.is_empty() {
        unknown = true;
        let detail = if matches!(clock_state, ClockEnvFileState::Hidden) {
            format!("{CLOCK_ENV_FILE_NAME} is hidden in this sandbox")
        } else {
            service_env
                .note
                .as_deref()
                .map(|note| format!("{CLOCK_ENV_FILE_NAME} is {}; {note}", clock_env.status))
                .unwrap_or_else(|| {
                    format!(
                        "{CLOCK_ENV_FILE_NAME} is {}; service launch environment unavailable",
                        clock_env.status
                    )
                })
        };
        reasons.push(format!(
            "cannot verify configured launch env vars: {} ({detail})",
            unverified_env_vars.join(", ")
        ));
    }
    if !config_errors.is_empty() {
        unknown = true;
        reasons.push(config_errors.join("; "));
    }

    let status = if degraded {
        ClockLaunchReadinessState::Degraded
    } else if unknown {
        ClockLaunchReadinessState::Unknown
    } else {
        ClockLaunchReadinessState::Ready
    };

    ClockLaunchReadiness {
        status,
        checked_env_vars,
        missing_env_vars,
        unverified_env_vars,
        login_auth_providers: login_auth_providers.into_iter().collect(),
        clock_env,
        service_env: ServiceLaunchEnvDiagnostics {
            source: service_env.source,
            observed: service_env.observed,
            present_names: service_present_names,
            note: service_env.note.clone(),
        },
        summary: (!reasons.is_empty()).then(|| reasons.join("; ")),
    }
}

/// Enabled crews normal workflow routing can select: the default lane plus
/// positive-weight entries across complexity, purpose (including review,
/// pre-landing review, and final recovery), and type-complexity pools.
fn routed_crew_names(config: &ResolvedConfig) -> Result<BTreeSet<String>, String> {
    let mut names = BTreeSet::new();
    if let Some(name) = &config.default_crew
        && routing_selects_crew(config, name)
    {
        names.insert(name.clone());
    }
    let mut extend_from_pool = |entries: &[String], key: &str, label: &str| -> Result<(), String> {
        if entries.is_empty() {
            return Ok(());
        }
        let pool = canonical_crew_pool(entries, &config.crews, key)
            .map_err(|error| format!("cannot inspect {label} crew pool: {error}"))?;
        names.extend(
            pool.entries
                .into_iter()
                .filter(|entry| entry.weight > 0)
                // `<crew>@auto` runs the same crew at an effort each draw
                // picks, so its credentials are the base crew's.
                .map(|entry| {
                    orbit_types::identity::auto_effort_base(&entry.name)
                        .unwrap_or(&entry.name)
                        .to_string()
                })
                .filter(|name| routing_selects_crew(config, name)),
        );
        Ok(())
    };
    for (complexity, entries) in [
        ("low", &config.complexity_crews.low),
        ("medium", &config.complexity_crews.medium),
        ("hard", &config.complexity_crews.hard),
        ("xhard", &config.complexity_crews.xhard),
    ] {
        if let Some(entries) = entries {
            let key = format!("workflow.{complexity}_complexity_crews");
            extend_from_pool(entries, &key, complexity)?;
        }
    }
    let purpose_crews = config.snapshot.purpose_crews();
    for purpose in CrewPurpose::ALL
        .into_iter()
        .filter(|purpose| purpose.has_purpose_key())
    {
        extend_from_pool(
            purpose_crews.pool(purpose),
            purpose.config_key(),
            &format!("purpose '{}'", purpose.as_str()),
        )?;
    }
    extend_from_pool(
        config.snapshot.final_recovery_crews(),
        FINAL_RECOVERY_CREWS_CONFIG_KEY,
        "purpose 'final_recovery'",
    )?;
    extend_from_pool(
        &config.operation.review_crew.value,
        REVIEW_CREW_KEY,
        "purpose 'review'",
    )?;
    extend_from_pool(
        &config.operation.pre_landing_review_crew.value,
        PRE_LANDING_REVIEW_CREW_KEY,
        "purpose 'pre_landing_review'",
    )?;
    let type_complexity_crews = config.snapshot.type_complexity_crews();
    for (task_type, tier, entries) in type_complexity_crews.iter() {
        let key = type_complexity_crews_key(task_type, tier);
        extend_from_pool(entries, &key, &format!("type '{task_type}' {tier}"))?;
    }
    Ok(names)
}

fn routing_selects_crew(config: &ResolvedConfig, name: &str) -> bool {
    match orbit_types::identity::find_crew(name, &config.crews) {
        Some(crew) => crew.enabled,
        None => true,
    }
}

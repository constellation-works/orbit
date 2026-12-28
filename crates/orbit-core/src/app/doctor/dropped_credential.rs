//! The `env-pass-dropped` row of `orbit doctor`: a routed crew's provider
//! credential that the global `execution.env.pass` lists and this workspace's
//! config file leaves out. Names and the file path only, never values.

use orbit_common::Env;
use orbit_common::security::child_env::DroppedPassCredentials;
use orbit_config::{ConfigRoots, ResolvedConfig};
use std::collections::BTreeSet;

use super::report::routed_crew_names;
use super::{WorkspaceDoctorResult, WorkspaceDoctorStatus};
use crate::runtime::Base;

const CHECK: &str = "env-pass-dropped";

/// The `env-pass-dropped` row for this workspace.
pub(super) fn doctor_check_dropped_credentials(runtime: &Base, env: &Env) -> WorkspaceDoctorResult {
    let row = |status, message: String, remediation: Option<String>| WorkspaceDoctorResult {
        check_name: CHECK.to_string(),
        status,
        message,
        remediation,
        call: None,
        duration_ms: 0,
    };
    let roots = ConfigRoots::new(runtime.global_root(), runtime.shared_root());
    // An unloadable config or unresolvable routing is the `provider-routing`
    // row's error; this one only says it could not look.
    let routed = ResolvedConfig::load(env, &roots)
        .ok()
        .and_then(|config| routed_crew_names(&config).ok().map(|names| (config, names)));
    let Some((config, names)) = routed else {
        return row(
            WorkspaceDoctorStatus::Skipped,
            "crew routing could not be resolved".to_string(),
            None,
        );
    };

    let mut crews = Vec::new();
    let mut dropped_names = BTreeSet::new();
    let mut workspace_config = None;
    if let Some(dropped) = config.execution_env.dropped_credentials() {
        for crew in names
            .iter()
            .filter_map(|name| orbit_types::identity::find_crew(name, &config.crews))
        {
            if let Some(lost) = dropped.for_provider(&crew.assignment.provider, &crew.env) {
                crews.push(format!("{} ({})", crew.name, crew.assignment.provider));
                dropped_names.extend(lost.names);
                workspace_config = Some(lost.workspace_config);
            }
        }
    }
    let Some(workspace_config) = workspace_config else {
        return row(
            WorkspaceDoctorStatus::Ok,
            "no routed crew's provider credential is dropped by this workspace's config file"
                .to_string(),
            None,
        );
    };
    let dropped = DroppedPassCredentials {
        workspace_config,
        names: dropped_names.into_iter().collect(),
    };
    row(
        WorkspaceDoctorStatus::Warning,
        format!(
            "routed crews {} may fail to authenticate: {}",
            crews.join(", "),
            dropped.cause()
        ),
        Some(format!(
            "{} If the claude or codex CLI's own login authenticates them instead, list that \
             provider in `execution.env.login_auth`.",
            dropped.fix()
        )),
    )
}

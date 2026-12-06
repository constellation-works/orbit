use clap::Args;
use orbit_common::Env;
use orbit_core::Core;
use orbit_core::app::plugin::{Command, Outcome, exec};
use orbit_core::app::plugin::{PluginTestOptions, PluginTestValidationGate};
use serde_json::json;
use std::ffi::OsStr;
use std::path::PathBuf;

use crate::command::{Block, CommandOut, Payload};
use crate::output::common::color::Domain;

#[derive(Args)]
pub struct PluginTestArgs {
    /// Plugin source: a directory holding `.orbit-plugin/plugin.yaml`, or
    /// that `.orbit-plugin` directory itself
    pub dir: PathBuf,
    /// Treat the source as a verified first-party checkout
    ///
    /// An `origin: orbit` manifest then runs as it would after a verified install.
    #[arg(long)]
    pub first_party: bool,
    /// Grants to consent to for this run (comma-separated)
    ///
    /// Consent to these grants for this run (repeatable, comma-separated):
    /// fs, network, env_pass, orbit_tools, unsandboxed, agent_tools. Same names as
    /// `orbit plugin enable --grant`. Required when the manifest asks for an
    /// unconfined backend, a write root that resolves outside the run's temp
    /// directory, `network: any`, or `env_pass`, unless `--accept-requested`
    /// is set. Does not record a host grant.
    #[arg(long = "grant", value_delimiter = ',')]
    pub grants: Vec<String>,
    /// Run under the profile the manifest requests
    ///
    /// That includes an unconfined backend, write roots outside the run's temp
    /// directory, `network: any`, and `env_pass`. Does not record a host grant.
    #[arg(long = "accept-requested")]
    pub accept_requested: bool,
    /// JSON file of fixture plugin keys over manifest defaults
    ///
    /// Caller `[plugins.<ns>]` settings are always excluded, even with --grant or
    /// --accept-requested. Strings support {{workspace}} and {{plugin_root}}.
    /// Does not record certification. There is no caller-config execution mode.
    #[arg(long, value_name = "FILE")]
    pub fixture_config: Option<PathBuf>,
    /// Run exactly one named conformance case
    #[arg(long = "case", value_name = "NAME")]
    pub case: Option<String>,
    /// Replace mismatched `expect.output` values with the actual output
    #[arg(long = "update-goldens")]
    pub update_goldens: bool,
}

impl PluginTestArgs {
    pub(super) fn execute_with_env(self, core: &Core, env: &Env) -> CommandOut {
        let configuration = self.fixture_config.as_ref().map_or_else(
            || "Configuration: manifest defaults; caller plugin settings excluded.".to_string(),
            |path| format!(
                "Configuration: manifest defaults plus fixture {}; caller plugin settings excluded.",
                path.display()
            ),
        );
        let Outcome::Tested(report) = exec(
            core,
            Command::Test {
                dir: self.dir,
                options: PluginTestOptions {
                    first_party: self.first_party,
                    grants: self.grants,
                    accept_requested: self.accept_requested,
                    case: self.case,
                    fixture_config: self.fixture_config.clone(),
                    update_goldens: self.update_goldens,
                    validation_gate: validation_gate_from_env(env),
                    require_sandbox_exec: env.orbit_require_sandbox_exec().and_then(OsStr::to_str)
                        == Some("1"),
                },
            },
        )?
        else {
            unreachable!("plugin command returned an unrelated outcome");
        };

        use crate::output::common::table::{Column, Table};
        use comfy_table::Cell;
        let mut table = Table::new(vec![
            Column::new("TEST").fixed(),
            Column::new("TOOL").fixed(),
            Column::new("RESULT").fixed(),
            Column::new("DETAIL"),
        ])
        .empty_message("this plugin ships no conformance goldens");
        for result in &report.results {
            table.add_row(vec![
                Cell::new(&result.name),
                Cell::new(&result.tool),
                crate::output::common::color::cell(
                    if result.updated {
                        "updated"
                    } else if result.deferred {
                        "deferred"
                    } else if result.passed {
                        "passed"
                    } else {
                        "failed"
                    },
                    Domain::JobState,
                ),
                Cell::new(&result.detail),
            ]);
        }

        let grant_line = format!(
            "{configuration}\nRequested grants: {}.",
            report.requested_grants
        );
        // Names the failing cases. The summary shows it, and a nonzero exit
        // records it on the audit row, so the row says what failed.
        let failure_line = || {
            format!(
                "{} of {} conformance test(s) failed against Orbit {}: {}",
                report.failures().len(),
                report.results.len(),
                report.orbit_version,
                report.failures().join(", ")
            )
        };
        let summary = if let Some(deferral) = &report.deferral {
            // Each notice leads its own line: the validation step and the
            // deferral handoff read them by prefix.
            format!(
                "{grant_line}\n{}\n{} conformance test(s) deferred to a host replay against \
                 Orbit {}: sandbox-exec cannot apply the plugin's profile inside this sandbox; {}",
                deferral.notices.join("\n"),
                report.results.len(),
                report.orbit_version,
                report.certification_note
            )
        } else if report.passed() {
            format!(
                "{grant_line}\n{} of {} conformance test(s) passed against Orbit {}; {}",
                report.results.len(),
                report.results.len(),
                report.orbit_version,
                report.certification_note
            )
        } else {
            format!("{grant_line}\n{}", failure_line())
        };
        let updated = report
            .results
            .iter()
            .filter(|result| result.updated)
            .count();
        let summary = if updated == 0 {
            summary
        } else {
            format!("{summary}\nUpdated {updated} golden expectation(s).")
        };
        let doc = json!({
            "name": report.name,
            "version": report.version,
            "root": report.root,
            "manifest_digest": report.manifest_digest,
            "orbit_version": report.orbit_version,
            "requested_grants": report.requested_grants,
            "configuration_source": if self.fixture_config.is_some() { "fixture_file" } else { "manifest_defaults" },
            "fixture_config": self.fixture_config,
            "passed": report.passed(),
            "deferred": report.deferral.is_some(),
            "notices": report
                .deferral
                .as_ref()
                .map(|deferral| deferral.notices.clone())
                .unwrap_or_default(),
            "certified": report.certified,
            "certification": report.certification_note,
            "results": report
                .results
                .iter()
                .map(|result| json!({
                    "name": result.name,
                    "tool": result.tool,
                    "passed": result.passed,
                    "deferred": result.deferred,
                    "updated": result.updated,
                    "detail": result.detail,
                }))
                .collect::<Vec<_>>(),
        });
        // A failing suite exits non-zero: `orbit plugin test` is a gate a
        // plugin's own CI runs, and a gate that always exits 0 is not one. A
        // suite deferred to a host replay exits 0 with its notices; only a
        // gate run that asked for a validation summary can defer.
        let exit_code = report.exit_code();
        let payload = Payload::blocks(doc, vec![Block::table(table), Block::text(summary)]);
        let payload = if exit_code == 0 {
            payload
        } else {
            payload.with_audit_message(failure_line())
        };
        Ok(payload.with_exit_code(exit_code).into())
    }
}

/// The validation gate a runner named through `ORBIT_VALIDATION_SUMMARY`,
/// `ORBIT_VALIDATION_GATE` and `ORBIT_VALIDATION_BASE`; `None` without a
/// summary path.
fn validation_gate_from_env(env: &Env) -> Option<PluginTestValidationGate> {
    let trimmed = |value: Option<&OsStr>| {
        value
            .and_then(OsStr::to_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    };
    Some(PluginTestValidationGate {
        summary: PathBuf::from(trimmed(env.orbit_validation_summary())?),
        command: trimmed(env.orbit_validation_gate()),
        base: trimmed(env.orbit_validation_base()),
    })
}

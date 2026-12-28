use clap::Args;
use orbit_core::Core;
use orbit_core::app::plugin::PluginAddOptions;
use orbit_core::app::plugin::{Command, Outcome, exec};

use super::support;
use super::support::{
    append_code_change_text, append_enable_report_text, code_change_json, enable_report_json,
    plugin_record, show_build_plan,
};
use crate::command::{CommandOut, ExecuteCore, Payload};

#[derive(Args)]
pub struct PluginAddArgs {
    /// Plugin source holding `.orbit-plugin/`: directory, `git+<url>#<ref>`, archive or URL
    pub source: String,
    /// Replace an existing install of the same version
    #[arg(long)]
    pub force: bool,
    /// `sha256:<hex>` the archive at an `https://` source must hash to
    #[arg(long)]
    pub digest: Option<String>,
    /// Enable the plugin as part of the install
    #[arg(long)]
    pub enable: bool,
    /// Record grants: fs, network, env_pass, orbit_tools, unsandboxed, agent_tools
    #[arg(long = "grant", value_delimiter = ',', requires = "enable")]
    pub grants: Vec<String>,
    /// Consent to build this source on this host
    #[arg(long)]
    pub allow_build: bool,
}

impl ExecuteCore for PluginAddArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let Outcome::Added(result) = exec(
            core,
            Command::Add {
                source: self.source,
                options: PluginAddOptions {
                    force: self.force,
                    digest: self.digest,
                    enable: self.enable,
                    grants: self.grants,
                    allow_build: self.allow_build,
                    show_build_plan: Some(show_build_plan),
                },
            },
        )?
        else {
            unreachable!("plugin command returned an unrelated outcome");
        };
        let summary = &result.summary;
        let mut text = format!(
            "Installed plugin '{}' v{} to {}",
            summary.name, summary.version, summary.install_path
        );
        if summary.tools.is_empty() {
            text.push_str("\nNo tools were registered; run `orbit plugin show` for details.");
        } else {
            text.push_str("\nTools:");
            for tool in &summary.tools {
                text.push_str(&format!("\n  {}", tool.name));
            }
        }
        append_code_change_text(&mut text, result.code_change.as_ref(), &summary.name);
        if let Some(diagnostic) = &summary.diagnostic {
            text.push_str(&format!("\n\n{diagnostic}"));
        } else if summary.status == orbit_types::plugin::PluginStatus::Disabled {
            text.push_str(&format!(
                "\n\nNext step:\n  orbit plugin enable {}",
                summary.name
            ));
        }
        // Same report `orbit plugin enable` renders, carried out of the
        // install rather than collapsed into the summary, so the seeded
        // schedules, skill links and warnings `--enable` produced here are
        // not only visible on the two-step `add` then `enable` path.
        support::append_agent_tool_consent_text(&mut text, summary);
        support::append_pages_consent_text(&mut text, summary);
        append_enable_report_text(&mut text, &result.seeded, &result.skills, &result.warnings);

        let mut doc = plugin_record(summary);
        doc["code_change"] = code_change_json(result.code_change.as_ref());
        enable_report_json(&mut doc, &result.seeded, &result.skills, &result.warnings);
        Ok(Payload::detail(doc, text).into())
    }
}

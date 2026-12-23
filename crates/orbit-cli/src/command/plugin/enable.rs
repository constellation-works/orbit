use clap::Args;
use orbit_core::Core;
use orbit_core::app::plugin::PluginEnableOptions;
use orbit_core::app::plugin::{Command, Outcome, exec};

use super::support;
use super::support::{PluginScope, append_enable_report_text, enable_report_json, plugin_record};
use crate::command::{CommandOut, ExecuteCore, Payload};

#[derive(Args)]
pub struct PluginEnableArgs {
    /// Plugin namespace
    pub name: String,
    /// Permission grants to record, or `none`, `all` or `requested`
    #[arg(long = "grant", value_delimiter = ',')]
    pub grants: Vec<String>,
    /// Follow a declared program's PATH symlink when it moves (repeatable)
    #[arg(long, value_name = "PROGRAM")]
    pub follow: Vec<String>,
    /// Overwrite a seeded routine or auto-task edited after Orbit wrote it
    #[arg(long)]
    pub force: bool,
    /// Enable state to write
    #[arg(long, value_enum, default_value_t = PluginScope::Host)]
    pub scope: PluginScope,
}

impl ExecuteCore for PluginEnableArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let Outcome::Enabled(result) = exec(
            core,
            Command::Enable {
                name: self.name,
                options: PluginEnableOptions {
                    grants: self.grants,
                    follow: self.follow,
                    force: self.force,
                },
                workspace: self.scope == PluginScope::Workspace,
            },
        )?
        else {
            unreachable!("plugin command returned an unrelated outcome");
        };
        let mut text = match self.scope {
            PluginScope::Host => format!(
                "Enabled plugin '{}' v{}. Its tools register on the next Orbit command.",
                result.summary.name, result.summary.version
            ),
            PluginScope::Workspace => format!(
                "Enabled plugin '{}' v{} in this workspace. Its tools register here on the \
                 next Orbit command.",
                result.summary.name, result.summary.version
            ),
        };
        let summary = &result.summary;
        support::append_agent_tool_consent_text(&mut text, summary);
        support::append_pages_consent_text(&mut text, summary);
        if self.scope == PluginScope::Host
            && summary.disabled_by == Some(orbit_types::plugin::PluginDisabledLayer::Workspace)
        {
            text.push_str(&format!(
                "\n\nThis workspace keeps it switched off; run `orbit plugin enable {} --scope \
                 workspace` to turn it on here too.",
                summary.name
            ));
        }
        if let Some(diagnostic) = &summary.diagnostic {
            text.push_str(&format!("\n\nPlugin is inactive: {diagnostic}"));
        }
        append_enable_report_text(&mut text, &result.seeded, &result.skills, &result.warnings);

        let mut doc = plugin_record(summary);
        enable_report_json(&mut doc, &result.seeded, &result.skills, &result.warnings);
        Ok(Payload::detail(doc, text).into())
    }
}

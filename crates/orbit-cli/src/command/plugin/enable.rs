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
    ///
    /// Complete permission grant set to record (repeatable, comma-separated):
    /// fs, network, env_pass, orbit_tools, unsandboxed, agent_tools — or one of the
    /// reserved words `none` (revoke every grant), `all` (every grant) or
    /// `requested` (exactly what the manifest asks for). Replaces the
    /// recorded set when present; omitting --grant preserves it. A tool whose
    /// plugin requests a grant it has not been given registers inactive.
    /// Scope fs to particular roots with `fs=<root>[,<root>]`, in the
    /// manifest's template language ({{workspace}}, {{plugin_state}},
    /// absolute, or relative to the plugin root); the sandbox then opens only
    /// where those roots and the manifest's request overlap. Write a bare
    /// relative root after the first as `./<root>`, so it is not read as a
    /// mistyped grant name. Plain fs grants every root the manifest requests.
    #[arg(long = "grant", value_delimiter = ',')]
    pub grants: Vec<String>,
    /// Follow a declared program's PATH symlink when its target changes (repeatable, host scope)
    #[arg(long, value_name = "PROGRAM")]
    pub follow: Vec<String>,
    /// Overwrite a seeded routine or auto-task edited after Orbit wrote it
    ///
    /// Without this, a customised file is preserved with a warning.
    #[arg(long)]
    pub force: bool,
    /// Enable state to write: `host` (default) or `workspace`
    ///
    /// `host` (the default) enables the plugin
    /// on this machine for every workspace. `workspace` only turns a
    /// host-enabled plugin back on in the selected workspace (`--workspace`
    /// or the current directory) and seeds its routines and auto-tasks there;
    /// it is refused while the host has the plugin disabled, and never
    /// records grants.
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

use clap::Args;
use orbit_core::Core;
use orbit_core::app::plugin::{Command, Outcome, exec};
use orbit_core::app::plugin::{PluginPermissionChange, PluginUpgradeOptions, PluginUpgradeResult};

use super::support::{append_code_change_text, code_change_json, plugin_record, show_build_plan};
use crate::command::{CommandOut, ExecuteCore, Payload};

#[derive(Args)]
pub struct PluginUpgradeArgs {
    /// Installed plugin namespace
    pub name: String,
    /// Explicit replacement source (required); recorded sources are not trusted
    pub source: Option<String>,
    /// `sha256:<hex>` the archive at an `https://` source must hash to
    #[arg(long)]
    pub digest: Option<String>,
    /// Record grants: fs, network, env_pass, orbit_tools, unsandboxed, agent_tools
    #[arg(long = "grant", value_delimiter = ',')]
    pub grants: Vec<String>,
    /// Consent to build this source on this host
    #[arg(long)]
    pub allow_build: bool,
}

impl ExecuteCore for PluginUpgradeArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let Outcome::Upgraded(result) = exec(
            core,
            Command::Upgrade {
                name: self.name,
                source: self.source,
                options: PluginUpgradeOptions {
                    digest: self.digest,
                    grants: self.grants,
                    allow_build: self.allow_build,
                    show_build_plan: Some(show_build_plan),
                },
            },
        )?
        else {
            unreachable!("plugin command returned an unrelated outcome");
        };
        let text = upgrade_text(&result);
        let mut doc = plugin_record(&result.summary);
        doc["permission_changes"] = serde_json::Value::Array(
            result
                .permission_changes
                .iter()
                .map(|change| {
                    serde_json::json!({
                        "grant": change.grant.as_str(),
                        "previous": change.previous,
                        "requested": change.requested,
                        "widened": change.widened,
                    })
                })
                .collect(),
        );
        doc["code_change"] = code_change_json(result.code_change.as_ref());
        doc["grants_reset"] = serde_json::json!(result.grants_reset);
        Ok(Payload::detail(doc, text).into())
    }
}

pub(super) fn upgrade_text(result: &PluginUpgradeResult) -> String {
    let summary = &result.summary;
    let mut text = format!(
        "Upgraded plugin '{}' to v{} at {}\nRequested permissions:",
        summary.name, summary.version, summary.install_path
    );
    if result.permission_changes.is_empty() {
        text.push_str(" unchanged");
    } else {
        for change in &result.permission_changes {
            text.push_str(&format_permission_change(change));
        }
    }
    append_code_change_text(&mut text, result.code_change.as_ref(), &summary.name);
    if let Some(diagnostic) = &summary.diagnostic {
        text.push_str(&format!("\n\n{diagnostic}"));
    }
    text
}

fn format_permission_change(change: &PluginPermissionChange) -> String {
    format!(
        "\n  {}: {} -> {}{}",
        change.grant,
        change.previous.as_deref().unwrap_or("(not requested)"),
        change.requested.as_deref().unwrap_or("(not requested)"),
        if change.widened { " (widened)" } else { "" }
    )
}

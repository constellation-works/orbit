use orbit_core::Core;
use orbit_core::app::plugin::{Command, Outcome, exec};
use orbit_types::plugin::PluginStatus;
use serde_json::json;

use crate::command::{Block, CommandOut, Payload};
use crate::output::common::color::{Domain, Role};

pub(super) fn execute_doctor(core: &Core) -> CommandOut {
    let Outcome::Diagnosed {
        results,
        stale_callbacks,
        issues,
    } = exec(core, Command::Doctor)?
    else {
        unreachable!("plugin command returned an unrelated outcome");
    };

    use crate::output::common::table::Cell;
    use crate::output::common::table::{Column, Table};
    let mut table = Table::new(vec![
        Column::new("PLUGIN").fixed(),
        Column::new("STATUS").fixed(),
        Column::new("NEXT STEP"),
    ])
    .empty_message("no plugins installed or pinned");
    let mut switched_off = std::collections::BTreeSet::new();
    for result in &results {
        // A plugin switched off in this workspace, or a build the operator
        // consented to, is their choice: shown, so the state stays visible,
        // but not counted as a finding.
        if result.intentional && result.status == PluginStatus::Disabled {
            switched_off.insert(&result.plugin);
        }
        table.add_row(vec![
            Cell::new(&result.plugin),
            crate::output::common::color::cell(result.status.as_str(), Domain::JobState),
            Cell::new(&result.message),
        ]);
    }
    let mut records = results
        .iter()
        .map(|result| {
            json!({
                "plugin": result.plugin,
                "status": result.status.as_str(),
                "message": result.message,
                "intentional": result.intentional,
            })
        })
        .collect::<Vec<_>>();
    if stale_callbacks > 0 {
        let message = format!(
            "{stale_callbacks} stale plugin callback session record(s); they will be removed when a plugin backend starts"
        );
        table.add_row(vec![
            Cell::new("plugin callbacks"),
            crate::output::common::color::cell("inactive", Domain::JobState),
            Cell::new(&message),
        ]);
        records.push(json!({
            "plugin": "plugin callbacks",
            "status": "inactive",
            "message": message,
        }));
    }

    let mut blocks = vec![Block::table(table)];
    if issues == 0 {
        let summary = if switched_off.is_empty() {
            "Every plugin is serving its tools.".to_string()
        } else {
            format!(
                "Every plugin enabled in this workspace is serving its tools ({} \
                 switched off here).",
                switched_off.len()
            )
        };
        // The blank line separates the summary from the table; with no rows
        // there is nothing above it to separate from.
        let separator = if results.is_empty() { "" } else { "\n" };
        blocks.push(Block::text(format!(
            "{separator}{}",
            crate::output::common::color::text(&summary, Role::Ok)
        )));
    } else {
        eprintln!("\n{issues} plugin(s) need attention.");
    }
    Ok(Payload::blocks(serde_json::Value::Array(records), blocks)
        .with_exit_code(i32::from(issues > 0))
        .into())
}

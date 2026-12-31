use clap::Args;
use orbit_core::Core;
use orbit_core::app::drain;
use orbit_core::app::run::exec;
use serde_json::json;

use super::format::summarize_error_message;
use crate::command::{CommandOut, ExecuteCore, Payload};
use crate::output::common::timestamp::short_utc_str;
use crate::parse::parse_since;

#[derive(Args)]
#[command(
    after_help = "Lists, newest first, the failure and release settlements that claimed leaves \
                  sent this owner. `orbit run history` here never lists them. `--no-reconcile` \
                  reports stored records as-is.\n\n\
                  Examples:\n  \
                  orbit run settlements\n  \
                  orbit run settlements --since 7d\n  \
                  orbit run settlements --since 2026-10-01T00:00:00Z --no-reconcile --json",
    after_long_help = "Lists, newest first, the failure and release settlements that claimed \
                       leaves on follower hosts sent this owner. `orbit run history` here never \
                       lists them. EVIDENCE is the most specific class the settlement carried. \
                       Without `--no-reconcile` the command recovers an interrupted commit \
                       before it reports.\n\n\
                       Evidence classes, failure accounting, run evidence and the JSON fields: \
                       installed Orbit skill \
                       `references/setup/distributed-drain-owner-surface.md`.\n\n\
                       Examples:\n  \
                       orbit run settlements\n  \
                       orbit run settlements --since 7d\n  \
                       orbit run settlements --since 2026-10-01T00:00:00Z --no-reconcile --json"
)]
pub struct RunSettlementsArgs {
    /// Only settlements since this RFC 3339 time or duration ago (7d, 24h)
    #[arg(long)]
    pub since: Option<String>,

    /// Report stored claim records as-is, without recovering an interrupted commit
    #[arg(long)]
    pub no_reconcile: bool,
}

impl ExecuteCore for RunSettlementsArgs {
    fn execute(self, core: &Core) -> CommandOut {
        let since = self.since.as_deref().map(parse_since).transpose()?;
        let settlements = exec(core, drain::settlements(since, !self.no_reconcile))?.value;
        let doc = json!({ "settlements": settlements });

        use crate::output::common::table::{Column, Table};
        // SETTLED_AT, MACHINE, EVIDENCE and CLASS are optional under width
        // pressure (hidden rightmost first, named on stderr); TASK, LEAF_RUN
        // and KIND stay whole.
        let mut table = Table::new(vec![
            Column::new("SETTLED_AT").fixed().optional(),
            Column::new("TASK").fixed(),
            Column::new("MACHINE").fixed().optional(),
            Column::new("LEAF_RUN").fixed(),
            Column::new("KIND").fixed(),
            Column::new("EVIDENCE").fixed().optional(),
            Column::new("CLASS").fixed().optional(),
            Column::new("REASON"),
        ])
        .empty_message("no claimed-leaf settlements recorded");
        for settlement in &settlements {
            use crate::output::common::table::Cell;
            let kind = doc_label(&settlement.kind);
            let class = doc_label(&settlement.failure_class);
            table.add_row(vec![
                Cell::new(short_utc_str(&settlement.settled_at)),
                Cell::new(&settlement.task_id),
                Cell::new(
                    settlement
                        .machine_name
                        .as_deref()
                        .unwrap_or(&settlement.machine_id),
                ),
                Cell::new(settlement.leaf_run_id.as_deref().unwrap_or("-")),
                Cell::new(kind),
                Cell::new(settlement.evidence),
                Cell::new(class),
                Cell::new(summarize_error_message(settlement.reason.as_deref())),
            ]);
        }
        let records = doc["settlements"].as_array().cloned().unwrap_or_default();
        Ok(Payload::enveloped_list(doc, records, table).into())
    }
}

/// A wire enum's JSON name, or `-` when absent.
fn doc_label<T: serde::Serialize>(value: &Option<T>) -> String {
    orbit_common::protocol::serde_string_label(value).unwrap_or_else(|| "-".to_string())
}

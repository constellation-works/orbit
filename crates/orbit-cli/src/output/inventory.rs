//! Output of `orbit ps`: a table of live processes, and the list as JSON.

use chrono::SecondsFormat;
use orbit_common::OrbitError;
use orbit_core::app::inventory::{ImageStatus, ProcessList};

use crate::output::common::payload::{Block, Payload};
use crate::output::common::table::{Column, Table};

fn image_label(image: ImageStatus) -> &'static str {
    match image {
        ImageStatus::Same => "same",
        ImageStatus::Other => "other",
        ImageStatus::Unknown => "unknown",
    }
}

/// The table and the JSON document of one list. Reasons for an incomplete
/// list follow the table on stderr, so a partial table is never read as whole.
pub(crate) fn payload(list: &ProcessList) -> Result<Payload, OrbitError> {
    let doc = serde_json::to_value(list)
        .map_err(|error| OrbitError::Execution(format!("serialize process list: {error}")))?;
    let empty = if list.complete {
        "No live Orbit processes"
    } else {
        "No live Orbit processes found; the lookup was incomplete"
    };
    let mut table = Table::new(vec![
        Column::new("ROLE").fixed(),
        Column::new("PID").number(),
        Column::new("STARTED").fixed(),
        Column::new("IMAGE").fixed(),
        Column::new("ROOT").path(),
    ])
    .keep_all_columns()
    .empty_message(empty);
    for process in &list.processes {
        table.add_row(vec![
            process.claimed.role.to_string(),
            process.claimed.pid.to_string(),
            process
                .claimed
                .started_at
                .to_rfc3339_opts(SecondsFormat::Secs, true),
            image_label(process.observed.image).to_string(),
            process.authority_root.display().to_string(),
        ]);
    }
    let mut blocks = vec![Block::table(table)];
    if !list.complete {
        blocks.push(Block::notice(format!(
            "Incomplete: {}",
            list.reasons.join("; ")
        )));
    }
    let records = doc["processes"].as_array().cloned().unwrap_or_default();
    Ok(Payload::blocks(doc, blocks).with_records(records))
}

//! Dashboard task labels derived from persisted run input.

use orbit_types::task::is_valid_orb_task_id;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

use crate::app::run::job_run_task_ids as task_ids;
use crate::app::task;
use crate::runtime::Stored;
use crate::{JobRun, OrbitError};

/// Titles of the tasks the selected runs reference: a keyed read per
/// referenced id from the settled snapshot, never a workspace listing and
/// never the commit boundary, so a held task writer does not stall Jobs
/// history. Run input is free-form, so ids that are not task ids are never
/// read and stay unlabelled.
pub(super) fn task_titles<'a>(
    runtime: &Stored,
    runs: impl IntoIterator<Item = &'a JobRun>,
) -> Result<BTreeMap<String, String>, OrbitError> {
    let ids: BTreeSet<_> = runs
        .into_iter()
        .flat_map(task_ids)
        .filter(|id| is_valid_orb_task_id(id))
        .collect();
    if ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    Ok(task::observe_task_metadata_for_ids(runtime, &ids)?
        .into_iter()
        .map(|task| (task.id, task.title))
        .collect())
}

pub(super) fn add_tasks(value: &mut Value, run: &JobRun, titles: &BTreeMap<String, String>) {
    let ids = task_ids(run);
    if ids.is_empty() {
        value["task_ids"] = Value::Null;
        value["tasks"] = Value::Null;
    } else {
        value["tasks"] = json!(
            ids.iter()
                .map(|id| json!({
                    "id": id,
                    "title": titles.get(id),
                }))
                .collect::<Vec<_>>()
        );
        value["task_ids"] = json!(ids);
    }
}

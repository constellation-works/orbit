#![allow(missing_docs)]
#![allow(clippy::expect_used, clippy::unwrap_used)]

//! `--acceptance-criteria` sets the criteria on `task` and `auto-task` alike,
//! and the older `--criterion` spelling still sets them on both.

use isolated_cli_fixture::Fixture;
use serde_json::json;

use crate::isolated_cli_fixture;

#[test]
fn acceptance_criteria_flag_sets_criteria_on_task_and_auto_task() {
    let fixture = Fixture::new();

    let task = fixture.json(&[
        "task",
        "add",
        "--title",
        "Old spelling",
        "--complexity",
        "low",
        "--criterion",
        "Old spelling still works",
        "--json",
    ]);
    assert_eq!(
        task["acceptance_criteria"],
        json!(["Old spelling still works"])
    );

    let added = fixture.json(&[
        "auto-task",
        "add",
        "--name",
        "criteria-spelling",
        "--every-minutes",
        "60",
        "--title",
        "Criteria spelling",
        "--acceptance-criteria",
        "Canonical spelling works",
        "--json",
    ]);
    assert_eq!(
        added["template"]["acceptance_criteria"],
        json!(["Canonical spelling works"])
    );

    let updated = fixture.json(&[
        "auto-task",
        "update",
        "criteria-spelling",
        "--acceptance-criteria",
        "Replaced through the canonical spelling",
        "--json",
    ]);
    assert_eq!(
        updated["template"]["acceptance_criteria"],
        json!(["Replaced through the canonical spelling"])
    );
}

//! What counts as running a schedule more often.

use orbit_automation::auto_tasks::frequency::runs_more_often;
use orbit_types::workflow::AutoTaskSchedule;
use serde_json::{Value, json};

fn schedule(value: Value) -> AutoTaskSchedule {
    serde_json::from_value(value).expect("schedule")
}

fn cron(expression: &str) -> AutoTaskSchedule {
    schedule(json!({"cron": expression}))
}

fn every(minutes: u64) -> AutoTaskSchedule {
    schedule(json!({"every_minutes": minutes}))
}

fn landed(threshold: u64, max_wait: u64) -> AutoTaskSchedule {
    schedule(json!({"deliveries_landed": {
        "branch": "main", "threshold": threshold, "max_wait_minutes": max_wait,
        "coverage": "landed_code_review_v1", "max_items": 20, "retries": 1,
    }}))
}

#[test]
fn only_a_provable_increase_runs_more_often() {
    let condition = || schedule(json!({"condition": {"scope": "workspace", "when": "true"}}));
    let guarded = schedule(json!({"every_minutes": 30, "when": "false"}));
    for (old, new, more) in [
        (every(60), every(30), true),
        (every(60), every(90), false),
        (every(60), every(60), false),
        (every(60), every(0), false),
        (landed(3, 360), landed(2, 360), true),
        (landed(3, 360), landed(4, 360), false),
        (landed(3, 360), landed(0, 360), false),
        (landed(3, 360), landed(2, 720), false),
        (cron("0 8 * * 1"), cron("0 8 * * *"), true),
        (cron("0 8 * * 1"), cron("0 8 * * 1,4"), true),
        (cron("40 */6 * * *"), cron("40 */3 * * *"), true),
        (cron("0 6 1 * *"), cron("0 6 1,15 * *"), true),
        (cron("0 8 * * 1"), cron("0 8 * * 1"), false),
        (cron("0 8 * * 1"), cron("0 9 * * *"), false),
        (cron("0 6 1 * *"), cron("0 6 * * 1"), false),
        (cron("0 8 * * *"), cron("0 8 * * 1"), false),
        (cron("0 8 * * 1"), cron("0 8,20 * * *"), false),
        (cron("0-0/2 1 * * 0"), cron("0 1 * * *"), false),
        (cron("0 8,9 31 2 *"), cron("0 8,9,10 31 2 *"), false),
        (cron("0 8,9 31 2 *"), cron("0 8,9 * 2 *"), true),
        (cron("0 8 * * 1"), cron("every morning"), false),
        (cron("0 8 * * 1"), cron("0 0 8 * * *"), false),
        (cron("0 8 * * 1"), cron("@daily"), false),
        (every(60), cron("* * * * *"), false),
        (cron("0 8 * * 1"), every(1), false),
        (every(60), landed(1, 1), false),
        (every(60), guarded, false),
        (condition(), condition(), false),
        (every(60), condition(), false),
    ] {
        assert_eq!(runs_more_often(&old, &new), more, "{old:?} -> {new:?}");
    }
}

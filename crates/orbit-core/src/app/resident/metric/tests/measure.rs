use crate::app::resident::metric::measure;

#[test]
fn notice_actions_and_subjects_are_not_task_targets() {
    assert!(!measure::metrics_action_targets_task_for_test(
        "notice.close",
        "ntc_action_kind"
    ));
    assert!(!measure::metrics_action_targets_task_for_test(
        "promote",
        "ntc_action_subject"
    ));
    assert!(measure::metrics_action_targets_task_for_test(
        "promote",
        "not-a-task-id"
    ));
    assert!(measure::metrics_action_targets_task_for_test(
        "promote",
        "ORB-99999999991"
    ));
    // A standing warn's notice key is not a task, whichever warn kind
    // carries it; a blocked-task escalation still names that task.
    for kind in ["warn", "warn-covered", "warn-escalation"] {
        assert!(!measure::metrics_action_targets_task_for_test(
            kind,
            "resident:orb-1:warn:pr-412"
        ));
    }
    assert!(measure::metrics_action_targets_task_for_test(
        "warn-escalation",
        "ORB-99999999991"
    ));
    assert!(measure::metrics_action_targets_task_for_test(
        "promote",
        "resident:orb-1:warn:pr-412"
    ));
}

//! The unknown-selector hint lists the whole projection vocabulary from the
//! same name list as the array, so the two cannot drift (ORB-24585).

use orbit_types::task::{
    TASK_SHOW_PROJECTION_FIELDS, TASK_SHOW_PROJECTION_FIELDS_CSV, unknown_task_show_field_message,
};

#[test]
fn unknown_field_message_lists_every_projection_field() {
    let message = unknown_task_show_field_message("not_a_task_field");
    let (_, valid_values) = message
        .split_once("Valid values: ")
        .expect("unknown-selector message names its valid values");
    let listed: Vec<&str> = valid_values.split(", ").collect();
    assert_eq!(
        listed, TASK_SHOW_PROJECTION_FIELDS,
        "valid-values list must match the projection vocabulary in order"
    );
    for field in TASK_SHOW_PROJECTION_FIELDS {
        assert!(
            message.contains(field),
            "valid-values list omits `{field}`: {message}"
        );
    }
    assert!(
        message.contains("completion_hold"),
        "valid-values list omits `completion_hold`: {message}"
    );
}

#[test]
fn unrelated_unknown_selector_ends_after_valid_values() {
    assert_eq!(
        unknown_task_show_field_message("not_a_task_field"),
        format!(
            "unknown field selector `not_a_task_field`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}"
        )
    );
}

#[test]
fn request_parameter_and_pilot_selectors_name_their_sources() {
    let hints = [
        (
            "pilot_assessment",
            "`pilot_assessment` is not a projection field; read `pilot_warnings`, `pilot_notes` or `readiness` for the pilot's findings, or the `pilot` object and `assessment_artifact` on a task-pilot receipt comment.",
        ),
        (
            "snapshot",
            "`snapshot` is a boolean request parameter, not a task-record projection field; pass `snapshot: true` with `workspace` to `orbit.task.show` for the bounded versioned snapshot.",
        ),
        (
            "workspace_id",
            "`workspace_id` is not a projection field; select the `workspace` projection for `{id, name}` or pass the `workspace` filter argument.",
        ),
    ];
    for (selector, recovery) in hints {
        assert_eq!(
            unknown_task_show_field_message(selector),
            format!(
                "unknown field selector `{selector}`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}. {recovery}"
            ),
            "the `{selector}` refusal must direct callers to its source"
        );
        assert!(
            !TASK_SHOW_PROJECTION_FIELDS.contains(&selector),
            "`{selector}` must stay outside the projection vocabulary"
        );
    }
}

#[test]
fn url_selector_message_explains_unprojected_single_task_result() {
    let message = unknown_task_show_field_message("url");

    assert_eq!(
        message,
        format!(
            "unknown field selector `url`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}. `url` is not a projection field; it is returned on an unprojected single-task result only when a public URL is configured. Omit `fields` to receive it."
        )
    );
    assert!(!TASK_SHOW_PROJECTION_FIELDS.contains(&"url"));
}

#[test]
fn pull_request_selectors_name_external_refs_as_their_source() {
    for selector in ["pr_url", "pr_number", "pr"] {
        assert_eq!(
            unknown_task_show_field_message(selector),
            format!(
                "unknown field selector `{selector}`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}. `{selector}` is not a projection field; use `pr_status` for the pull-request status and `external_refs` for the pull-request URL and number (the latest `github-pr` ref is first)."
            ),
            "the `{selector}` refusal must direct callers to the PR reference"
        );
        assert!(
            !TASK_SHOW_PROJECTION_FIELDS.contains(&selector),
            "`{selector}` must stay outside the projection vocabulary"
        );
    }
}

#[test]
fn blocked_reason_selector_names_history_as_its_source() {
    assert_eq!(
        unknown_task_show_field_message("blocked_reason"),
        format!(
            "unknown field selector `blocked_reason`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}. `blocked_reason` is not a task projection field; select `history` to read the status-transition note that records why the task was blocked."
        )
    );
    assert!(!TASK_SHOW_PROJECTION_FIELDS.contains(&"blocked_reason"));
}

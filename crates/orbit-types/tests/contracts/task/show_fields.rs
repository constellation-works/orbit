//! The unknown-selector hint lists the whole projection vocabulary from the
//! same name list as the array, so the two cannot drift (ORB-24585).

use orbit_types::task::{
    ExternalRef, TASK_SHOW_PROJECTION_FIELDS, TASK_SHOW_PROJECTION_FIELDS_CSV,
    is_task_show_projection_field, ordered_external_refs_for_show, unknown_task_show_field_message,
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
                "unknown field selector `{selector}`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}. `{selector}` is not a projection field; use `pr_status` for the pull-request status and `external_refs` for the pull-request number and recorded URL (the latest `github-pr` ref is first; its `id` is the number and its `url` is present only when recorded)."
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
fn pull_request_hint_qualifies_number_only_refs() {
    for selector in ["pr_url", "pr_number", "pr"] {
        let message = unknown_task_show_field_message(selector);
        assert!(
            message.contains("its `id` is the number"),
            "the `{selector}` hint must say where the PR number lives: {message}"
        );
        assert!(
            message.contains("its `url` is present only when recorded"),
            "the `{selector}` hint must say when the URL is available: {message}"
        );
    }
}

#[test]
fn mixed_github_pr_refs_keep_latest_first_and_recorded_url() {
    let stored = vec![
        ExternalRef::github_pr_with_url("42", Some("https://github.com/o/r/pull/42"))
            .expect("older PR ref with URL"),
        ExternalRef::github_pr("43").expect("latest PR ref without URL"),
        ExternalRef::try_new("jira".to_string(), "ENG-1".to_string(), None).expect("non-PR ref"),
    ];
    let ordered = ordered_external_refs_for_show(&stored);
    assert_eq!(
        ordered
            .iter()
            .map(|reference| reference.id.as_str())
            .collect::<Vec<_>>(),
        vec!["43", "42", "ENG-1"],
        "the latest recorded `github-pr` stays first and non-PR refs follow"
    );
    assert_eq!(
        ordered[0].url, None,
        "a number-only `github-pr` ref carries no URL"
    );
    assert_eq!(
        ordered[1].url.as_deref(),
        Some("https://github.com/o/r/pull/42"),
        "the recorded URL survives the show ordering"
    );
    let serialized = serde_json::to_value(&ordered).expect("refs serialize");
    assert_eq!(serialized[0]["id"], "43");
    assert!(
        serialized[0].get("url").is_none(),
        "a number-only ref serializes without `url`: {serialized}"
    );
    assert_eq!(serialized[1]["url"], "https://github.com/o/r/pull/42");
}

#[test]
fn block_selector_names_hold_and_history_as_its_source() {
    assert_eq!(
        unknown_task_show_field_message("block"),
        format!(
            "unknown field selector `block`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}. `block` is not a task projection field; select `hold` for an active hold or `history` to read the status-transition note that records why the task was blocked."
        )
    );
    assert!(!TASK_SHOW_PROJECTION_FIELDS.contains(&"block"));
    assert_eq!(
        unknown_task_show_field_message("blocked_by"),
        format!(
            "unknown field selector `blocked_by`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}. Use `dependencies`, `resolved_dependencies` or `relations` instead."
        )
    );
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

#[test]
fn crew_source_selector_names_unprojected_record_as_its_source() {
    assert_eq!(
        unknown_task_show_field_message("crew_source"),
        format!(
            "unknown field selector `crew_source`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}. `crew_source` is not a projection field; it is returned when `fields` is omitted and records the task's crew assignment provenance. For projected crew data, select `crew`, `resolved_crew` or `crew_model`."
        )
    );
    assert!(
        !is_task_show_projection_field("crew_source"),
        "`crew_source` must stay outside the projection vocabulary"
    );
    assert!(
        !unknown_task_show_field_message("not_a_task_field").contains("crew_source"),
        "the `crew_source` hint must not leak into unrelated unknown-selector refusals"
    );
}

#[test]
fn resolvable_pilot_admission_hold_selector_names_unprojected_record_as_its_source() {
    assert_eq!(
        unknown_task_show_field_message("resolvable_pilot_admission_hold"),
        format!(
            "unknown field selector `resolvable_pilot_admission_hold`. Valid values: {TASK_SHOW_PROJECTION_FIELDS_CSV}. `resolvable_pilot_admission_hold` is not a projection field; it is returned when `fields` is omitted. It is derived independently of `pilot_warnings`."
        )
    );
    assert!(
        !is_task_show_projection_field("resolvable_pilot_admission_hold"),
        "`resolvable_pilot_admission_hold` must stay outside the projection vocabulary"
    );
    assert!(
        !unknown_task_show_field_message("not_a_task_field")
            .contains("resolvable_pilot_admission_hold"),
        "the `resolvable_pilot_admission_hold` hint must not leak into unrelated unknown-selector refusals"
    );
}

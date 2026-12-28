use serde_json::json;

use crate::app::task::TaskFieldsResultPolicy;

/// The CLI requests an omitted field before the call, so no working write
/// reaches the refusal, and `orbit.task.reject` is not agent-facing. The table
/// pins that a selected field is requested and never dropped silently, for
/// each owned write and for no other tool.
#[test]
fn a_write_never_silently_drops_a_selected_sidecar() {
    let selected = ["comments".to_string()];
    let without_comments = json!({"id": "ORB-00001"});
    for (tool, owned) in [
        ("orbit.task.add", true),
        ("orbit.task.update", true),
        ("orbit.task.reject", true),
        ("orbit.task.show", false),
        ("orbit.task.list", false),
        ("orbit.search", false),
    ] {
        let original = json!({"field": "status"});
        let mut input = original.clone();
        TaskFieldsResultPolicy::request_selected_fields(tool, &mut input, &selected).unwrap();
        let expected = if owned {
            json!({"fields": ["status", "comments"]})
        } else {
            original
        };
        assert_eq!(input, expected, "{tool}");

        let policy = TaskFieldsResultPolicy::for_call(tool, &input).unwrap();
        let checked = policy.ensure_selected_fields(&selected, &without_comments);
        if owned {
            let message = checked.unwrap_err().to_string();
            assert!(
                message.contains(
                    "requested field `comments` is not in the tool output. Task writes omit \
                     `comments` and `history` by default; pass --input \
                     '{\"fields\":[\"comments\"]}' (or \"field\":\"comments\") to request them \
                     from the tool."
                ),
                "{tool}: {message}"
            );
        } else {
            checked.unwrap();
        }
    }

    for tool in ["orbit.task.add", "orbit.task.update", "orbit.task.reject"] {
        for field in ["id", "tags", "relations", "readiness", "terminal"] {
            let policy = TaskFieldsResultPolicy::for_call(tool, &json!({"field": field})).unwrap();
            assert!(policy.answers_bare_field(), "{tool} {field}");
            assert!(
                policy
                    .ensure_selected_fields(&["history".into()], &json!({}))
                    .is_err()
            );
        }
        let keyed =
            TaskFieldsResultPolicy::for_call(tool, &json!({"field": "id", "fields": ["id"]}))
                .unwrap();
        assert!(!keyed.answers_bare_field());
    }
    assert!(
        !TaskFieldsResultPolicy::for_call("orbit.task.show", &json!({"field":"terminal"}))
            .unwrap()
            .answers_bare_field()
    );
    assert!(
        TaskFieldsResultPolicy::for_call("orbit.task.show", &json!({"field":"readiness"}))
            .unwrap()
            .answers_bare_field()
    );

    let policy = TaskFieldsResultPolicy::for_call(
        "orbit.task.update",
        &json!({"request_id":"r", "field":"artifacts"}),
    )
    .unwrap();
    for receipt in [
        json!({"conflict": {"code":"revision_conflict"}}),
        json!({"mutation_applied": false}),
        json!({"accepted": true, "refresh_error":"failed"}),
    ] {
        assert!(policy.is_guarded_outcome(&receipt));
    }
    assert!(!policy.is_guarded_outcome(&json!({"items": [1]})));
    let ordinary =
        TaskFieldsResultPolicy::for_call("orbit.task.update", &json!({"field":"readiness"}))
            .unwrap();
    assert!(!ordinary.is_guarded_outcome(&json!({"accepted":true})));
}

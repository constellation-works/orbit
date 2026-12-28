use serde_json::json;

use crate::app::task::TaskFieldsResultPolicy;

/// The CLI requests an omitted field before the call, so no working write
/// reaches the refusal, and `orbit.task.reject` is not agent-facing. The table
/// pins that a selected field is requested and never dropped silently, for
/// each owned write and for no other tool. It also pins that a JSON `null`
/// projection key is absent and that a malformed `field` never refuses before
/// the tool runs.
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

        let policy = TaskFieldsResultPolicy::for_call(tool, &input);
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
            let policy = TaskFieldsResultPolicy::for_call(tool, &json!({"field": field}));
            assert!(policy.answers_bare_field(), "{tool} {field}");
            assert!(
                policy
                    .ensure_selected_fields(&["history".into()], &json!({}))
                    .is_err()
            );
        }
        let keyed =
            TaskFieldsResultPolicy::for_call(tool, &json!({"field": "id", "fields": ["id"]}));
        assert!(!keyed.answers_bare_field());

        for input in [
            json!({"field": null}),
            json!({"field": null, "fields": null}),
        ] {
            assert!(
                !TaskFieldsResultPolicy::for_call(tool, &input).answers_bare_field(),
                "{tool} {input}"
            );
        }
        assert!(
            TaskFieldsResultPolicy::for_call(tool, &json!({"fields": null, "field": "relations"}))
                .answers_bare_field(),
            "{tool}"
        );
        for field in [json!(123), json!(""), json!(["a", 1])] {
            assert!(
                !TaskFieldsResultPolicy::for_call(tool, &json!({"field": field}))
                    .answers_bare_field(),
                "{tool} {field}"
            );
        }
        for input in [
            json!({"fields": null}),
            json!({"fields": 123}),
            json!({"fields": ""}),
            json!({"fields": ["a", 1]}),
            json!({"fields": 123, "field": "status"}),
        ] {
            let policy = TaskFieldsResultPolicy::for_call(tool, &input);
            assert!(!policy.answers_bare_field(), "{tool} {input}");
            assert_eq!(policy.bare_field_name(), None, "{tool} {input}");
        }
    }

    let mut null_projection = json!({"field": null, "fields": null});
    TaskFieldsResultPolicy::request_selected_fields(
        "orbit.task.update",
        &mut null_projection,
        &selected,
    )
    .unwrap();
    assert_eq!(null_projection, json!({"fields": ["comments"]}));
    let mut malformed = json!({"request_id": "r", "field": 123});
    TaskFieldsResultPolicy::request_selected_fields("orbit.task.update", &mut malformed, &selected)
        .unwrap();
    assert_eq!(malformed, json!({"request_id": "r", "field": 123}));
    let mut malformed_fields = json!({"fields": 123});
    TaskFieldsResultPolicy::request_selected_fields(
        "orbit.task.update",
        &mut malformed_fields,
        &selected,
    )
    .unwrap();
    assert_eq!(malformed_fields, json!({"fields": 123}));

    for tool in ["orbit.task.add", "orbit.task.update"] {
        for field in [json!(null), json!(123), json!("")] {
            let guarded =
                TaskFieldsResultPolicy::for_call(tool, &json!({"request_id": "r", "field": field}));
            assert!(!guarded.answers_bare_field(), "{tool} {field}");
            assert!(
                guarded.is_guarded_outcome(&json!({"accepted": true})),
                "{tool} {field}"
            );
        }
    }

    assert!(
        !TaskFieldsResultPolicy::for_call("orbit.task.show", &json!({"field":"terminal"}))
            .answers_bare_field()
    );
    assert!(
        TaskFieldsResultPolicy::for_call("orbit.task.show", &json!({"field":"readiness"}))
            .answers_bare_field()
    );
    assert!(
        !TaskFieldsResultPolicy::for_call("orbit.task.show", &json!({"field": null}))
            .answers_bare_field()
    );

    let policy = TaskFieldsResultPolicy::for_call(
        "orbit.task.update",
        &json!({"request_id":"r", "field":"artifacts"}),
    );
    for receipt in [
        json!({"conflict": {"code":"revision_conflict"}}),
        json!({"mutation_applied": false}),
        json!({"accepted": true, "refresh_error":"failed"}),
    ] {
        assert!(policy.is_guarded_outcome(&receipt));
    }
    assert!(!policy.is_guarded_outcome(&json!({"items": [1]})));
    let ordinary =
        TaskFieldsResultPolicy::for_call("orbit.task.update", &json!({"field":"readiness"}));
    assert!(!ordinary.is_guarded_outcome(&json!({"accepted":true})));

    // The retained name is the transport's wrapping key: a bare projection
    // keeps its input `field` name so CLI `--fields` filtering drops or keeps
    // it by that name, never under a selected key. Keyed, malformed, null,
    // multi-field and non-projecting calls retain no name.
    for tool in ["orbit.task.add", "orbit.task.update", "orbit.task.reject"] {
        for field in ["id", "status", "relations", "readiness", "terminal"] {
            let policy = TaskFieldsResultPolicy::for_call(tool, &json!({"field": field}));
            assert_eq!(policy.bare_field_name(), Some(field), "{tool} {field}");
            assert!(policy.answers_bare_field(), "{tool} {field}");
        }
    }
    for (tool, input) in [
        ("orbit.task.show", json!({"field": "status"})),
        ("orbit.task.show", json!({"field": "readiness"})),
        ("orbit.task.show", json!({"field": "relations"})),
    ] {
        let field = input["field"].as_str().unwrap();
        assert_eq!(
            TaskFieldsResultPolicy::for_call(tool, &input).bare_field_name(),
            Some(field),
            "{tool} {field}"
        );
    }
    for (tool, input) in [
        ("orbit.task.show", json!({"field": "terminal"})),
        ("orbit.task.show", json!({"field": "delivery"})),
        (
            "orbit.task.show",
            json!({"snapshot": true, "field": "revision", "limit": 1}),
        ),
        (
            "orbit.task.update",
            json!({"field": "id", "fields": ["id"]}),
        ),
        ("orbit.task.update", json!({"field": ["id", "status"]})),
        ("orbit.task.update", json!({"field": null})),
        ("orbit.task.update", json!({"field": 123})),
        ("orbit.task.update", json!({"field": ""})),
        ("orbit.task.update", json!({"fields": null})),
        ("orbit.task.update", json!({"fields": 123})),
        (
            "orbit.task.update",
            json!({"fields": 123, "field": "status"}),
        ),
        ("orbit.task.show", json!({"field": 123})),
        ("orbit.task.show", json!({"field": ""})),
        ("orbit.task.show", json!({"fields": null})),
        ("orbit.task.show", json!({"fields": 123})),
        ("orbit.task.show", json!({"fields": 123, "field": "status"})),
        ("orbit.task.update", json!({})),
        ("orbit.task.list", json!({"field": "status"})),
        ("orbit.search", json!({"field": "status"})),
    ] {
        let policy = TaskFieldsResultPolicy::for_call(tool, &input);
        assert_eq!(policy.bare_field_name(), None, "{tool} {input}");
        assert!(!policy.answers_bare_field(), "{tool} {input}");
    }
    // Without both a snapshot and a `limit`, no note joins the value.
    for input in [
        json!({"snapshot": true, "field": "revision"}),
        json!({"snapshot": true, "field": "revision", "limit": null}),
        json!({"snapshot": false, "field": "revision", "limit": 1}),
    ] {
        assert_eq!(
            TaskFieldsResultPolicy::for_call("orbit.task.show", &input).bare_field_name(),
            Some("revision"),
            "{input}"
        );
    }
    // A null `fields` key is absent, so the bare name survives.
    assert_eq!(
        TaskFieldsResultPolicy::for_call(
            "orbit.task.update",
            &json!({"fields": null, "field": "relations"})
        )
        .bare_field_name(),
        Some("relations")
    );
}

use orbit_types::tool::ExecutionResult;
use orbit_types::workflow::RequiredGate;
use serde_json::{Value, json};

use crate::builtin::github::classic_protection::{
    classic_protection_absent, classic_protection_checks,
};

fn failed(stdout: &str, stderr: &str) -> ExecutionResult {
    ExecutionResult {
        success: false,
        timed_out: false,
        stdout: stdout.to_string(),
        stderr: stderr.to_string(),
        exit_code: Some(1),
        duration_ms: 0,
        output: None,
    }
}

#[test]
fn not_found_is_absent_and_other_failures_are_not() {
    let not_protected = r#"{"message":"Branch not protected","status":"404"}"#;
    assert!(classic_protection_absent(&failed(
        not_protected,
        "gh: Branch not protected (HTTP 404)\n"
    )));
    assert!(classic_protection_absent(&failed(
        "",
        "gh: Not Found (HTTP 404)"
    )));
    assert!(!classic_protection_absent(&failed(
        r#"{"message":"Resource not accessible","status":"403"}"#,
        "gh: Resource not accessible; see HTTP 404 notes (HTTP 403)"
    )));
    assert!(!classic_protection_absent(&failed(
        "",
        "HTTP 403: forbidden (HTTP 404)"
    )));
    assert!(!classic_protection_absent(&failed(
        r#"{"status":"403"}"#,
        "gh: Not Found (HTTP 404)"
    )));
    assert!(!classic_protection_absent(&failed(
        "",
        "gh: unavailable (HTTP 500)"
    )));
}

#[test]
fn checks_and_contexts_union_and_null_means_none() {
    let body = json!({
        "enforce_admins": {"enabled": false},
        "required_status_checks": {
            "strict": false,
            "contexts": ["ci (ubuntu-latest)", "ci (macos-latest)", "legacy"],
            "checks": [
                {"context": "ci (ubuntu-latest)", "app_id": 15368},
                {"context": "ci (macos-latest)", "app_id": null}
            ]
        }
    });
    let checks = classic_protection_checks("main", &body).unwrap();
    assert_eq!(
        checks,
        vec![
            RequiredGate {
                context: "ci (ubuntu-latest)".into(),
                app_id: Some(15368),
            },
            RequiredGate {
                context: "ci (macos-latest)".into(),
                app_id: None,
            },
            RequiredGate {
                context: "legacy".into(),
                app_id: None,
            },
        ]
    );
    assert!(
        classic_protection_checks("main", &json!({"required_status_checks": null}))
            .unwrap()
            .is_empty()
    );

    let document = json!({
        "url": "https://api.github.com/repos/acme/repo/branches/main/protection",
        "enforce_admins": {"enabled": false},
        "required_signatures": {"enabled": true}
    });
    assert!(
        classic_protection_checks("main", &document)
            .unwrap()
            .is_empty()
    );
    assert!(classic_protection_checks("other", &document).is_err());
    let mut nested = document.clone();
    nested["url"] =
        json!("https://api.github.com/repos/acme/repo/branches/release%2Fnext/protection");
    assert!(
        classic_protection_checks("release/next", &nested)
            .unwrap()
            .is_empty()
    );
    assert!(classic_protection_checks("release%2Fnext", &nested).is_err());
    for invalid in [json!({}), json!({"message": "unavailable"}), json!([])] {
        assert!(classic_protection_checks("main", &invalid).is_err());
    }
    for (key, value) in [
        ("url", json!("https://api.github.com/repos/acme/repo")),
        ("enforce_admins", json!({"enabled": "false"})),
        ("required_signatures", Value::Null),
        ("message", json!("unavailable")),
        ("required_status_checks", json!({})),
    ] {
        let mut invalid = document.clone();
        invalid[key] = value;
        assert!(
            classic_protection_checks("main", &invalid).is_err(),
            "{key}"
        );
    }
}

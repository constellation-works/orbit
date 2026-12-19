//! A base branch's required status checks: classic branch protection
//! (`GET /repos/{owner}/{repo}/branches/{branch}/protection`) and repository
//! rulesets (`GET /repos/{owner}/{repo}/rules/branches/{branch}`).
//!
//! Each required check keeps its source app. Only GitHub's own 404 answer to
//! the protection read means the branch has no classic protection. Any other
//! failure, and any document this reader cannot read completely, is
//! unreadable and must not be treated as "no required checks".

use orbit_types::tool::ExecutionResult;
use orbit_types::workflow::RequiredGate;
use serde_json::Value;

/// Whether `result` is GitHub's 404 answer to the classic-protection read,
/// which means the branch has no classic protection.
///
/// The status is read, never searched for: `gh` ends a failed `gh api` call
/// with one `gh: <message> (HTTP <status>)` line on stderr, and the error body
/// it prints on stdout names the same status when it names one. A 403, a
/// timeout, or a diagnostic that merely mentions 404 is not this answer.
pub fn classic_protection_absent(result: &ExecutionResult) -> bool {
    if result.success || result.timed_out || result.exit_code != Some(1) {
        return false;
    }
    let Some(line) = result
        .stderr
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
    else {
        return false;
    };
    let reported_404 = line.starts_with("gh: ")
        && line
            .strip_suffix(")")
            .and_then(|rest| rest.rsplit_once(" (HTTP "))
            .is_some_and(|(_, status)| status == "404");
    if !reported_404 {
        return false;
    }
    let body = result.stdout.trim();
    if body.is_empty() {
        return true;
    }
    let Ok(Value::Object(body)) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    match body.get("status") {
        None => true,
        Some(Value::String(status)) => status == "404",
        Some(Value::Number(status)) => status.as_u64() == Some(404),
        Some(_) => false,
    }
}

/// The checks a classic protection document requires.
///
/// `required_status_checks: null` means the branch is protected but requires
/// no checks. A document that omits that field, or names a check without a
/// context or with an unreadable app, is unreadable. An `app_id` of `null` or
/// `-1` accepts any source.
pub fn classic_protection_checks(body: &Value) -> Result<Vec<RequiredGate>, String> {
    let body = body
        .as_object()
        .ok_or_else(|| "classic branch protection was not an object".to_string())?;
    let required = body
        .get("required_status_checks")
        .ok_or_else(|| "classic branch protection omitted required_status_checks".to_string())?;
    if required.is_null() {
        return Ok(Vec::new());
    }
    let required = required
        .as_object()
        .ok_or_else(|| "required_status_checks was not an object".to_string())?;
    if !required.contains_key("checks") && !required.contains_key("contexts") {
        return Err("required_status_checks named neither checks nor contexts".to_string());
    }
    let mut gates = Vec::new();
    let mut pinned = Vec::new();
    if let Some(listed) = required.get("checks") {
        let listed = listed
            .as_array()
            .ok_or_else(|| "required_status_checks.checks was not a list".to_string())?;
        for check in listed {
            let context = context_name(check.get("context"))?;
            let app_id = source_app(check.get("app_id"), &context)?;
            pinned.push(context.clone());
            push_gate(&mut gates, RequiredGate { context, app_id });
        }
    }
    if let Some(listed) = required.get("contexts") {
        let listed = listed
            .as_array()
            .ok_or_else(|| "required_status_checks.contexts was not a list".to_string())?;
        for name in listed {
            let context = context_name(Some(name))?;
            // `contexts` repeats each entry of `checks` without its app; that
            // repetition must not widen a pinned source to any app.
            if !pinned.contains(&context) {
                push_gate(
                    &mut gates,
                    RequiredGate {
                        context,
                        app_id: None,
                    },
                );
            }
        }
    }
    Ok(gates)
}

/// The checks the effective rules for a branch require.
///
/// A truncated page (100 rules), a rule without a readable type, or a
/// `required_status_checks` rule without a readable list is unreadable. An
/// `integration_id` that is absent, `null` or `-1` accepts any source.
pub fn ruleset_required_checks(rules: &Value) -> Result<Vec<RequiredGate>, String> {
    let rules = rules
        .as_array()
        .ok_or_else(|| "effective rules were not a list".to_string())?;
    if rules.len() >= 100 {
        return Err("effective rules were truncated".to_string());
    }
    let mut gates = Vec::new();
    for rule in rules {
        let kind = rule
            .get("type")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|kind| !kind.is_empty())
            .ok_or_else(|| "an effective rule omitted its type".to_string())?;
        if kind != "required_status_checks" {
            continue;
        }
        let checks = rule
            .pointer("/parameters/required_status_checks")
            .and_then(Value::as_array)
            .ok_or_else(|| "a required_status_checks rule omitted its checks".to_string())?;
        for check in checks {
            let context = context_name(check.get("context"))?;
            let app_id = source_app(check.get("integration_id"), &context)?;
            push_gate(&mut gates, RequiredGate { context, app_id });
        }
    }
    Ok(gates)
}

fn context_name(value: Option<&Value>) -> Result<String, String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| "a required status check omitted its context".to_string())
}

fn source_app(value: Option<&Value>, context: &str) -> Result<Option<u64>, String> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) if value.as_i64() == Some(-1) => Ok(None),
        Some(value) => value
            .as_u64()
            .filter(|id| *id > 0)
            .map(Some)
            .ok_or_else(|| format!("required check '{context}' named an unreadable app")),
    }
}

fn push_gate(gates: &mut Vec<RequiredGate>, gate: RequiredGate) {
    if !gates.contains(&gate) {
        gates.push(gate);
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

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
        let checks = classic_protection_checks(&body).unwrap();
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
            classic_protection_checks(&json!({"required_status_checks": null}))
                .unwrap()
                .is_empty()
        );
        assert!(classic_protection_checks(&json!({})).is_err());
    }
}

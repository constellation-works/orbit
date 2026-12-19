//! Classic branch protection (`GET /repos/{owner}/{repo}/branches/{branch}/protection`).
//!
//! Rulesets are a separate source. A 404 means this branch has no classic
//! protection; any other failure is unreadable and must not be treated as
//! "no required checks".

use serde_json::Value;

/// One context classic branch protection requires.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassicProtectionCheck {
    /// Status context or check name.
    pub context: String,
    /// Provider app id when the protection document names one. `None` is any app.
    pub app_id: Option<u64>,
}

/// Whether `message` is GitHub's not-found answer for a branch with no classic
/// protection. Other failures, including 403, are not this.
pub fn classic_protection_absent(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("http 404") || lower.contains("404 not found")
}

/// Contexts in a classic protection document.
///
/// `required_status_checks: null` means the branch is protected but requires
/// no checks. A document that omits that field, or names a check without a
/// context, is unreadable.
pub fn classic_protection_checks(body: &Value) -> Result<Vec<ClassicProtectionCheck>, String> {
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
    let mut checks = Vec::new();
    if let Some(listed) = required.get("checks") {
        let listed = listed
            .as_array()
            .ok_or_else(|| "required_status_checks.checks was not a list".to_string())?;
        for check in listed {
            let context = context_name(check.get("context"))?;
            let app_id = match check.get("app_id") {
                None | Some(Value::Null) => None,
                Some(value) => {
                    let id = value.as_i64().ok_or_else(|| {
                        format!("required check '{context}' named an unreadable app")
                    })?;
                    if id <= 0 { None } else { Some(id as u64) }
                }
            };
            push_check(&mut checks, context, app_id);
        }
    }
    if let Some(listed) = required.get("contexts") {
        let listed = listed
            .as_array()
            .ok_or_else(|| "required_status_checks.contexts was not a list".to_string())?;
        for name in listed {
            let context = context_name(Some(name))?;
            push_check(&mut checks, context, None);
        }
    }
    Ok(checks)
}

fn context_name(value: Option<&Value>) -> Result<String, String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| "a required status check omitted its context".to_string())
}

fn push_check(checks: &mut Vec<ClassicProtectionCheck>, context: String, app_id: Option<u64>) {
    if let Some(existing) = checks.iter_mut().find(|check| check.context == context) {
        if existing.app_id.is_none() {
            existing.app_id = app_id;
        }
        return;
    }
    checks.push(ClassicProtectionCheck { context, app_id });
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn not_found_is_absent_and_other_failures_are_not() {
        assert!(classic_protection_absent("HTTP 404: Not Found"));
        assert!(classic_protection_absent("gh: Not Found (HTTP 404)"));
        assert!(!classic_protection_absent(
            "HTTP 403: Resource not accessible"
        ));
        assert!(!classic_protection_absent("HTTP 500: unavailable"));
    }

    #[test]
    fn checks_and_contexts_union_and_null_means_none() {
        let body = json!({
            "enforce_admins": {"enabled": false},
            "required_status_checks": {
                "strict": false,
                "contexts": ["ci (ubuntu-latest)", "ci (macos-latest)"],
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
                ClassicProtectionCheck {
                    context: "ci (ubuntu-latest)".into(),
                    app_id: Some(15368),
                },
                ClassicProtectionCheck {
                    context: "ci (macos-latest)".into(),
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

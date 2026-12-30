//! Shared claim-read normalization for the `runtime` integration binary.
//!
//! A claim read renders `age_seconds` from the current time, so two reads of
//! an unchanged claim compare unequal whenever they fall into different
//! seconds. Tests that prove a refused operation left a claim untouched
//! compare the read through [`without_age`]: only the age is left out, every
//! other field is still compared.

use serde_json::Value;

/// Serialize `read` and remove every `age_seconds` field, at any depth.
pub(crate) fn without_age<T>(read: T) -> Value
where
    T: serde::Serialize,
{
    let mut value = serde_json::to_value(read).expect("claim read serializes");
    remove_age(&mut value);
    value
}

fn remove_age(value: &mut Value) {
    match value {
        Value::Object(fields) => {
            fields.remove("age_seconds");
            for field in fields.values_mut() {
                remove_age(field);
            }
        }
        Value::Array(items) => {
            for item in items {
                remove_age(item);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::without_age;

    #[test]
    fn age_only_difference_compares_equal() {
        let before = json!([{"claim": {"claim_id": "c1", "phase": "running"}, "age_seconds": 3}]);
        let after = json!([{"claim": {"claim_id": "c1", "phase": "running"}, "age_seconds": 4}]);
        assert_eq!(without_age(after), without_age(before));
    }

    #[test]
    fn any_other_field_difference_still_compares_unequal() {
        let before = json!([{"claim": {"claim_id": "c1", "phase": "running"}, "age_seconds": 3}]);
        let after = json!([{"claim": {"claim_id": "c1", "phase": "revoked"}, "age_seconds": 3}]);
        assert_ne!(without_age(after), without_age(before));
    }

    #[test]
    fn nested_age_is_removed_and_other_fields_kept() {
        let read = json!({"claim": {"claim_id": "c1"}, "age_seconds": 3, "updated_at": "t"});
        assert_eq!(
            without_age(read),
            json!({"claim": {"claim_id": "c1"}, "updated_at": "t"})
        );
    }
}

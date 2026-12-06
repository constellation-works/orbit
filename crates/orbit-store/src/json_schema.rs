//! JSON Schema draft validation and compilation helper for stored skill/tool schemas; imports `orbit-common` only.

use jsonschema::{Draft, Validator};
use orbit_common::OrbitError;
use serde_json::Value;

/// Check `schema` and compile it. A document without `$schema`, with an
/// unrecognized one or with the versionless `json-schema.org/schema` URI is
/// Draft 7, the draft stored schemas have always been validated against; a
/// Draft 7, 2019-09 or 2020-12 URI selects that draft.
pub fn validate_schema_document(schema: &Value, context: &str) -> Result<Validator, OrbitError> {
    enforce_minimum_supported_draft(schema, context)?;
    let draft = select_draft(schema);
    jsonschema::options()
        .with_draft(draft)
        .build(schema)
        .map_err(|err| {
            OrbitError::SkillValidation(format!(
                "{context} must be a valid JSON Schema document: {err}"
            ))
        })
}

/// The draft an author's schema compiles under. No `$schema`, an unrecognized
/// one and the versionless `json-schema.org/schema` URI (which the crate maps
/// to its moving default, 2020-12) all keep Draft 7; a Draft 7, 2019-09 or
/// 2020-12 URI selects that draft.
fn select_draft(schema: &Value) -> Draft {
    let versionless = schema
        .get("$schema")
        .and_then(Value::as_str)
        .is_some_and(|uri| {
            matches!(
                uri.trim_end_matches('#'),
                "http://json-schema.org/schema" | "https://json-schema.org/schema"
            )
        });
    if versionless {
        return Draft::Draft7;
    }
    match Draft::Draft7.detect(schema) {
        Draft::Unknown => Draft::Draft7,
        draft => draft,
    }
}

fn enforce_minimum_supported_draft(schema: &Value, context: &str) -> Result<(), OrbitError> {
    let Some(uri) = schema
        .as_object()
        .and_then(|obj| obj.get("$schema"))
        .and_then(Value::as_str)
    else {
        return Ok(());
    };

    let uri_lower = uri.to_ascii_lowercase();
    if uri_lower.contains("draft-03")
        || uri_lower.contains("draft-04")
        || uri_lower.contains("draft-05")
        || uri_lower.contains("draft-06")
    {
        return Err(OrbitError::SkillValidation(format!(
            "{context} declares unsupported JSON Schema draft in '$schema': {uri}"
        )));
    }
    Ok(())
}

//! JSON Schema draft validation and compilation helper for stored skill/tool schemas; imports `orbit-common` only.

use jsonschema::{Draft, Validator};
use orbit_common::OrbitError;
use serde_json::Value;

/// Check `schema` and compile it. A document without `$schema`, or with an
/// unrecognized one, is Draft 7, the draft stored schemas have always been
/// validated against; a Draft 7, 2019-09 or 2020-12 URI selects that draft.
pub fn validate_schema_document(schema: &Value, context: &str) -> Result<Validator, OrbitError> {
    enforce_minimum_supported_draft(schema, context)?;
    let draft = match Draft::Draft7.detect(schema) {
        Draft::Unknown => Draft::Draft7,
        draft => draft,
    };
    jsonschema::options()
        .with_draft(draft)
        .build(schema)
        .map_err(|err| {
            OrbitError::SkillValidation(format!(
                "{context} must be a valid JSON Schema document: {err}"
            ))
        })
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

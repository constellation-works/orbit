//! Optional guarded modes of existing task verbs, sharing the transactional write path.

use orbit_common::OrbitError;
use orbit_common::governance::operation::{OperationVerb, ParamType};
use orbit_common::governance::task::TaskVerb;
use orbit_common::protocol::tool_input::{reject_unknown_tool_fields, required_string};
use serde_json::{Value, json};

use crate::task_guarded_selectors::GUARDED_SELECTOR_KEYS;
use crate::{OrbitBuiltinAction, ToolContext};

const CREATE_ENVELOPE_KEYS: &[&str] = &["workspace", "request_id", "model"];

const UPDATE_ENVELOPE_KEYS: &[&str] = &[
    "workspace",
    "request_id",
    "id",
    "expected_revision",
    "model",
];

const CREATE_REQUIRED_KEYS: &[&str] = &[
    "workspace",
    "request_id",
    "title",
    "description",
    "acceptance_criteria",
];

const UPDATE_REQUIRED_KEYS: &[&str] = &["workspace", "request_id", "id", "expected_revision"];

const REVIEW_REQUIRED_KEYS: &[&str] = &[
    "workspace",
    "request_id",
    "id",
    "expected_revision",
    "verdict",
];

type Projection = Option<(Vec<String>, bool)>;

pub(crate) fn is_guarded(input: &Value) -> bool {
    GUARDED_SELECTOR_KEYS
        .iter()
        .any(|key| input.get(*key).is_some())
}

/// The guarded mode a write selects and the fields its handler accepts.
///
/// For creation the mode is always creation; for updates a present `verdict`
/// selects review, else a present `comment` selects comment, else the write is
/// an edit. The returned slice is the mode's accepted fields, without the
/// envelope.
fn guarded_mode(create: bool, input: &Value) -> (&'static [&'static str], &'static str) {
    if create {
        (
            &[
                "title",
                "description",
                "acceptance_criteria",
                "priority",
                "crew",
            ],
            "creation",
        )
    } else if input.get("verdict").is_some() {
        (&["verdict", "complete"], "review")
    } else if input.get("comment").is_some() {
        (&["comment"], "comment")
    } else {
        (
            &[
                "status",
                "title",
                "description",
                "acceptance_criteria",
                "priority",
                "crew",
            ],
            "edit",
        )
    }
}

/// Check only this guarded mode's accepted fields against their declared
/// types. The original values reach the desktop host unchanged, so string
/// lists must already be arrays and boolean strings are never normalized.
fn validate_guarded_write_fields(
    input: &Value,
    create: bool,
    allowed: &[&str],
) -> Result<(), OrbitError> {
    let spec = if create {
        TaskVerb::Add
    } else {
        TaskVerb::Update
    }
    .spec();
    let envelope = if create {
        CREATE_ENVELOPE_KEYS
    } else {
        UPDATE_ENVELOPE_KEYS
    };
    let mut fields = serde_json::Map::new();
    for param in spec
        .wire_params()
        .filter(|param| allowed.contains(&param.name) || envelope.contains(&param.name))
    {
        let Some(value) = input.get(param.name) else {
            continue;
        };
        if value.is_null() {
            // Guarded creation names a null `title` like an omission, with its
            // selector and requirements, instead of the spec's plain refusal.
            if create && param.name == "title" {
                continue;
            }
            if param.required {
                return Err(OrbitError::InvalidInput(format!(
                    "missing `{}`",
                    param.name
                )));
            }
            continue;
        }
        if matches!(
            param.param_type,
            ParamType::StringList | ParamType::EnumList(_)
        ) && !value.is_array()
        {
            return Err(OrbitError::InvalidInput(format!(
                "`{}` must be an array of strings",
                param.name
            )));
        }
        fields.insert(param.name.to_string(), value.clone());
    }
    spec.parse_input_fields(Value::Object(fields))?;
    Ok(())
}

fn guarded_selectors_present(input: &Value) -> Vec<&str> {
    GUARDED_SELECTOR_KEYS
        .iter()
        .copied()
        .filter(|key| input.get(*key).is_some())
        .collect()
}

fn quote_list(names: &[&str]) -> String {
    names
        .iter()
        .map(|name| format!("'{name}'"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Refusal for a guarded write carrying fields outside its allowed set.
///
/// The message keeps the `unknown field(s)` prefix (and any `did you mean`
/// hint) from [`reject_unknown_tool_fields`], then names the guarded key(s)
/// that selected the guarded mode, lists the fields that mode accepts, and
/// says to drop the guarded keys for an ordinary write.
fn reject_guarded_unknown_fields(
    input: &Value,
    keys: &[&str],
    create: bool,
    mode: &str,
    accepted: &[&str],
) -> Result<(), OrbitError> {
    if let Err(previous) = reject_unknown_tool_fields(input, keys) {
        let suggestions = previous
            .did_you_mean()
            .map(|names| names.to_vec())
            .unwrap_or_default();
        let unknown = input
            .as_object()
            .map(|object| {
                object
                    .keys()
                    .filter(|key| {
                        let key = key.as_str();
                        !orbit_common::protocol::tool_input::TOOL_INPUT_TRANSPORT_WRAPPER_KEYS
                            .contains(&key)
                            && !keys.contains(&key)
                    })
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let hint = suggestions
            .first()
            .map(|name| format!(" (did you mean '{name}'?)"))
            .unwrap_or_default();
        let unknown_part = if unknown.len() == 1 {
            format!("unknown field '{}'{hint}", unknown[0])
        } else {
            format!("unknown fields '{}'{hint}", unknown.join("', '"))
        };
        let present = guarded_selectors_present(input);
        let selectors = if present.is_empty() {
            "'request_id'".to_string()
        } else {
            quote_list(&present)
        };
        let verb = if present.len() == 1 {
            "selects"
        } else {
            "select"
        };
        let noun = if create {
            "guarded creation".to_string()
        } else {
            format!("guarded update ({mode})")
        };
        let accepted_list = quote_list(accepted);
        let envelope = if create {
            quote_list(CREATE_ENVELOPE_KEYS)
        } else {
            quote_list(UPDATE_ENVELOPE_KEYS)
        };
        let remedy = if create {
            "drop 'request_id' for an ordinary create".to_string()
        } else {
            format!(
                "drop {} for an ordinary update",
                quote_list(GUARDED_SELECTOR_KEYS)
            )
        };
        let message = format!(
            "{unknown_part}; {selectors} {verb} {noun}, which accepts only {accepted_list} (plus {envelope}); {remedy}"
        );
        return Err(OrbitError::invalid_input_with_suggestions(
            message,
            suggestions,
        ));
    }
    Ok(())
}

fn guarded_missing_required_field(
    input: &Value,
    field: &str,
    required: &[&str],
    create: bool,
) -> OrbitError {
    let missing: Vec<_> = required
        .iter()
        .copied()
        .filter(|key| input.get(*key).is_none_or(Value::is_null))
        .collect();
    let selectors = guarded_selectors_present(input);
    let verb = if selectors.len() == 1 {
        "selects"
    } else {
        "select"
    };
    let mode = if create {
        "guarded creation"
    } else {
        "guarded update"
    };
    let remedy = if create {
        format!("drop {} for an ordinary create", quote_list(&selectors))
    } else {
        "read 'expected_revision' from orbit.task.show with snapshot: true; drop 'request_id', 'expected_revision', 'verdict', 'complete' for an ordinary update".to_string()
    };
    let previous = orbit_common::protocol::tool_input::missing_tool_field(input, field);
    let suggestions = previous
        .did_you_mean()
        .map(|names| names.to_vec())
        .unwrap_or_default();
    let prefix = match previous {
        OrbitError::InvalidInput(message) | OrbitError::InvalidInputDiagnostic { message, .. } => {
            message
        }
        other => other.to_string(),
    };
    let message = format!(
        "{prefix}; {} {verb} {mode}, which requires {}; missing {}; {remedy}",
        quote_list(&selectors),
        quote_list(required),
        quote_list(&missing)
    );
    OrbitError::invalid_input_with_suggestions(message, suggestions)
}

fn guarded_required_string(input: &Value, field: &str, create: bool) -> Result<String, OrbitError> {
    if input.get(field).is_some() {
        return required_string(input, &[field], field);
    }
    let required = if create {
        CREATE_REQUIRED_KEYS
    } else {
        UPDATE_REQUIRED_KEYS
    };
    Err(guarded_missing_required_field(
        input, field, required, create,
    ))
}

fn guarded_required_field(
    input: &Value,
    field: &str,
    required: &[&str],
    create: bool,
) -> Result<(), OrbitError> {
    if input.get(field).is_some_and(|value| !value.is_null()) {
        return Ok(());
    }
    Err(guarded_missing_required_field(
        input, field, required, create,
    ))
}

fn prepare(mut input: Value, create: bool) -> Result<(Value, Projection), OrbitError> {
    if !create && let Some(object) = input.as_object_mut() {
        orbit_common::governance::task::normalize_task_id_alias(object)?;
    }
    if !create && input.get("complete").is_some() && input.get("verdict").is_none_or(Value::is_null)
    {
        return Err(guarded_missing_required_field(
            &input,
            "verdict",
            REVIEW_REQUIRED_KEYS,
            false,
        ));
    }
    let (allowed, mode) = guarded_mode(create, &input);
    validate_guarded_write_fields(&input, create, allowed)?;
    let workspace = guarded_required_string(&input, "workspace", create)?;
    let request_id = guarded_required_string(&input, "request_id", create)?;
    let mut operation = serde_json::Map::new();
    if create {
        operation.insert("kind".into(), json!("create"));
    } else {
        operation.insert(
            "id".into(),
            json!(guarded_required_string(&input, "id", create)?),
        );
        operation.insert(
            "expected_revision".into(),
            json!(guarded_required_string(
                &input,
                "expected_revision",
                create
            )?),
        );
        let kind = match mode {
            "review" => "review",
            "comment" => "comment",
            _ => "edit",
        };
        operation.insert("kind".into(), json!(kind));
    };
    let projection = if !create && mode == "review" {
        super::operation::response_projection(
            &input,
            super::operation::GUARDED_REVIEW_RESPONSE_FIELDS,
        )?
    } else {
        None
    };
    let mut keys = vec!["workspace", "request_id", "model"];
    let mut accepted = allowed.to_vec();
    if !create && mode == "review" {
        keys.extend(["fields", "field"]);
        accepted.extend(["fields", "field"]);
    }
    if !create {
        keys.extend(["id", "expected_revision"]);
    }
    keys.extend(allowed);
    reject_guarded_unknown_fields(&input, &keys, create, mode, &accepted)?;
    if create {
        guarded_required_field(&input, "acceptance_criteria", CREATE_REQUIRED_KEYS, true)?;
        for field in ["title", "description"] {
            if input.get(field).is_none_or(Value::is_null) {
                return Err(guarded_missing_required_field(
                    &input,
                    field,
                    CREATE_REQUIRED_KEYS,
                    true,
                ));
            }
            required_string(&input, &[field], field)?;
        }
    }
    let values = allowed
        .iter()
        .filter_map(|key| input.get(*key).map(|value| ((*key).into(), value.clone())))
        .collect::<serde_json::Map<String, Value>>();
    if operation["kind"] == "edit" {
        operation.insert("fields".into(), Value::Object(values));
    } else {
        operation.extend(values);
    }
    let mut request =
        json!({"workspace":workspace, "request_id":request_id, "operation":operation});
    if let Some(model) = input.get("model") {
        request["model"] = model.clone();
    }
    Ok((request, projection))
}

pub(super) fn validate(input: &Value, create: bool) -> Result<(), OrbitError> {
    prepare(input.clone(), create).map(|_| ())
}

pub(super) fn write(ctx: &ToolContext, input: Value, create: bool) -> Result<Value, OrbitError> {
    let (request, projection) = prepare(input, create)?;
    let result = crate::builtin::orbit::execute_host_action(
        ctx,
        request,
        OrbitBuiltinAction::DesktopTaskWrite,
    )?;
    // Outcome receipts must remain distinguishable even when a caller selects
    // only a payload field (including the unkeyed `field` form). Keep their
    // accompanying diagnostics and recovery information together as well.
    if result.get("conflict").is_some()
        || result.get("mutation_applied") == Some(&Value::Bool(false))
        || result.get("accepted") == Some(&Value::Bool(true))
    {
        return Ok(result);
    }
    Ok(super::operation::project_response(result, projection))
}

/// `orbit.task.add`'s schema extension: guarded creation's conditionals,
/// without weakening ordinary creation's requirements.
///
/// Relation types and `regression_from` attribution are not repeated on the
/// wire schema; they live in the installed Orbit skill `references/task-fields-*.md` references.
pub(super) fn extend_create_schema(value: &mut Value) {
    add_hold_schema(value);
    value["allOf"] = json!([{
        "if":{"required":["request_id"]},
        "then":{"required":["workspace","description","acceptance_criteria"],"propertyNames":{"enum":["workspace","request_id","title","description","acceptance_criteria","priority","crew"]},"properties":{"acceptance_criteria":{"type":"array","items":{"type":"string"}},"crew":{"type":["string","null"]}}},
        "else":{"required":["description","complexity"]}
    }]);
    // Nullable crew is used only by guarded creation; ordinary creation still
    // parses and validates its existing field semantics at the host boundary.
    value["properties"]["crew"]["type"] = json!(["string", "null"]);
}

/// `orbit.task.update`'s schema extension: a review verdict is an object, and
/// guarded writes keep their conditionals. The verdict's fields are documented
/// in the installed Orbit skill `references/task-fields-*.md` references; the host still
/// validates the object.
pub(super) fn extend_update_schema(value: &mut Value) {
    add_hold_schema(value);
    value["properties"]["verdict"] = json!({
        "type": "object",
        "description": "Review verdict."
    });
    value["allOf"] = json!([{
        "if":{"anyOf":[{"required":["request_id"]},{"required":["expected_revision"]},{"required":["verdict"]},{"required":["complete"]}]},
        "then":{"required":["workspace","request_id","expected_revision"],"oneOf":[
            {"required":["verdict"],"propertyNames":{"enum":["workspace","request_id","id","expected_revision","verdict","complete","fields","field"]}},
            {"required":["comment"],"propertyNames":{"enum":["workspace","request_id","id","expected_revision","comment"]}},
            {"propertyNames":{"enum":["workspace","request_id","id","expected_revision","status","title","description","acceptance_criteria","priority","crew"]},"properties":{"acceptance_criteria":{"type":"array","items":{"type":"string"}}}}
        ]}
    }]);
}

/// The wire schema names only the hold object. The host checks its fields
/// (`TaskHoldText` rejects unknown fields and validates length and text) and
/// reads `{}` as a release, so the operator `tools/list` stays within its byte
/// budget. The fields are documented in the installed Orbit skill references.
fn add_hold_schema(value: &mut Value) {
    let hold = &mut value["properties"]["hold"];
    let description = hold["description"].take();
    *hold = json!({"type": "object", "description": description});
}

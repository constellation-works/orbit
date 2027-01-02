//! Bridging a plugin tool's JSON Schema and the registry's flat
//! [`ToolParam`] list, plus the schema a plugin tool is loaded with. The
//! registry, `orbit tool show` and the MCP adapter all speak parameters; a
//! manifest speaks JSON Schema.

use jsonschema::Draft;
use jsonschema::error::{TypeKind, ValidationErrorKind};
use jsonschema::paths::{Location, LocationSegment};
use orbit_common::governance::tool_schema::tool_input_schema_for;
use orbit_types::tool::ToolParam;
use serde_json::{Map, Value};
use std::sync::Arc;

use super::tool::bounded;

/// Keywords whose value is instance data rather than a subschema: a `$ref`
/// key inside one of them is a plain object the tool exchanges, not a
/// reference this walk may read.
const SCHEMA_DATA_KEYWORDS: &[&str] = &["const", "enum", "default", "examples"];

const MAX_INPUT_VIOLATIONS: usize = 8;

/// Bounded input-schema violations plus how many additional errors were left
/// out after the per-call detail cap.
pub(crate) struct InputViolations {
    pub(crate) details: Vec<String>,
    pub(crate) omitted: usize,
}

/// A tool schema and the validator compiled from it, once, at load.
///
/// Compiling here is what makes a nested unresolvable `$ref` or an invalid
/// keyword refuse *that plugin* while it is being read (§4.9) instead of
/// failing every call it is ever asked to check, and it keeps schema
/// compilation off the per-call path.
#[derive(Clone)]
pub struct CompiledSchema {
    schema: Value,
    validator: Arc<jsonschema::Validator>,
}

impl CompiledSchema {
    /// Check every `$ref` and compile `schema`, describing the first problem.
    pub fn compile(schema: Value) -> Result<Self, String> {
        refuse_unresolvable_refs(&schema, &schema)?;
        let validator = compile_validator(&schema)
            .map_err(|error| format!("the schema does not compile: {error}"))?;
        Ok(Self {
            schema,
            validator: Arc::new(validator),
        })
    }

    /// The document this validator was compiled from.
    pub fn schema(&self) -> &Value {
        &self.schema
    }

    /// Every way `instance` violates the schema, as one diagnostic; `None`
    /// when it validates.
    pub fn violations(&self, instance: &Value) -> Option<String> {
        let details = self
            .validator
            .iter_errors(instance)
            .map(|error| {
                let path = error.instance_path().to_string();
                if path.is_empty() {
                    error.to_string()
                } else {
                    format!("{path}: {error}")
                }
            })
            .collect::<Vec<_>>();
        (!details.is_empty()).then(|| details.join("; "))
    }

    /// Input diagnostics never include caller-provided values, keys or paths.
    /// A top-level argument is named only when the schema declares it, and its
    /// type, allowed values and limits are quoted from the schema, never from
    /// the instance. A missing required name is quoted, from the schema, only
    /// for the input itself; a violation inside an argument names the argument.
    pub(crate) fn input_violations(&self, instance: &Value) -> Option<InputViolations> {
        let mut details = Vec::new();
        let mut omitted = 0usize;
        for error in self.validator.iter_errors(instance) {
            if details.len() < MAX_INPUT_VIOLATIONS {
                details.push(self.describe_input_violation(error.kind(), error.instance_path()));
            } else {
                omitted = omitted.saturating_add(1);
            }
        }
        (!details.is_empty()).then_some(InputViolations { details, omitted })
    }

    fn describe_input_violation(&self, error: &ValidationErrorKind, path: &Location) -> String {
        let segments = path.iter().collect::<Vec<_>>();
        match error {
            ValidationErrorKind::Required { property } if segments.is_empty() => {
                let name = property.as_str().unwrap_or("property");
                let name: String = name.chars().take(80).collect();
                format!("required property '{name}' is missing")
            }
            ValidationErrorKind::AdditionalProperties { .. }
            | ValidationErrorKind::UnevaluatedProperties { .. }
                if segments.is_empty() =>
            {
                "unexpected argument".to_string()
            }
            _ => {
                let (subject, declared) = match segments.first() {
                    Some(LocationSegment::Property(name)) => match self.declared_argument(name) {
                        Some(property) => {
                            (format!("argument '{}'", bounded(name, 80)), Some(property))
                        }
                        None => ("an argument".to_string(), None),
                    },
                    _ => ("the input".to_string(), None),
                };
                // These report at the object holding the property, so one
                // under an argument is about the argument's contents.
                let about_contents = matches!(
                    error,
                    ValidationErrorKind::Required { .. }
                        | ValidationErrorKind::AdditionalProperties { .. }
                        | ValidationErrorKind::UnevaluatedProperties { .. }
                );
                match segments.as_slice() {
                    [] => describe_violation(&subject, error),
                    [LocationSegment::Property(_)] if !about_contents => {
                        describe_violation(&subject, error)
                    }
                    _ => match declared.and_then(declared_type) {
                        Some(kind) => format!(
                            "{subject} (type {kind}) has a nested value that does not satisfy its schema"
                        ),
                        None => {
                            format!("{subject} has a nested value that does not satisfy its schema")
                        }
                    },
                }
            }
        }
    }

    /// The schema's own declaration of a top-level argument, when it has one.
    fn declared_argument(&self, name: &str) -> Option<&Value> {
        self.schema
            .get("properties")
            .and_then(Value::as_object)
            .and_then(|properties| properties.get(name))
    }
}

impl std::fmt::Debug for CompiledSchema {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompiledSchema")
            .field("schema", &self.schema)
            .finish_non_exhaustive()
    }
}

/// The validator is a pure function of the document, so comparing documents
/// compares what two compiled schemas accept.
impl PartialEq for CompiledSchema {
    fn eq(&self, other: &Self) -> bool {
        self.schema == other.schema
    }
}

/// The declared type of a top-level argument, as its schema writes it.
fn declared_type(property: &Value) -> Option<String> {
    match property.get("type")? {
        Value::String(kind) => Some(kind.clone()),
        Value::Array(kinds) => {
            let names = kinds.iter().filter_map(Value::as_str).collect::<Vec<_>>();
            (!names.is_empty()).then(|| names.join(" or "))
        }
        _ => None,
    }
}

/// One violation of a top-level argument or of the input itself, described
/// from the schema keyword that failed. The subject is already rendered.
fn describe_violation(subject: &str, error: &ValidationErrorKind) -> String {
    match error {
        ValidationErrorKind::Type { kind } => {
            format!("{subject} must be of type {}", type_names(kind))
        }
        ValidationErrorKind::Enum { options } => {
            let allowed = match options.as_ref() {
                Value::Array(items) => items
                    .iter()
                    .map(|item| item.to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                other => other.to_string(),
            };
            format!("{subject} must be one of {}", bounded(&allowed, 240))
        }
        ValidationErrorKind::Constant { expected_value } => {
            format!(
                "{subject} must be {}",
                bounded(&expected_value.to_string(), 120)
            )
        }
        ValidationErrorKind::Minimum { limit } => format!("{subject} must be at least {limit}"),
        ValidationErrorKind::Maximum { limit } => format!("{subject} must be at most {limit}"),
        ValidationErrorKind::ExclusiveMinimum { limit } => {
            format!("{subject} must be greater than {limit}")
        }
        ValidationErrorKind::ExclusiveMaximum { limit } => {
            format!("{subject} must be less than {limit}")
        }
        ValidationErrorKind::MinLength { limit } => {
            format!("{subject} must be at least {limit} characters")
        }
        ValidationErrorKind::MaxLength { limit } => {
            format!("{subject} must be at most {limit} characters")
        }
        ValidationErrorKind::MinItems { limit } => {
            format!("{subject} must have at least {limit} items")
        }
        ValidationErrorKind::MaxItems { limit } => {
            format!("{subject} must have at most {limit} items")
        }
        ValidationErrorKind::Pattern { pattern } => {
            format!("{subject} must match the pattern {}", bounded(pattern, 120))
        }
        _ => format!("{subject} does not satisfy the schema"),
    }
}

fn type_names(kind: &TypeKind) -> String {
    match kind {
        TypeKind::Single(kind) => kind.to_string(),
        TypeKind::Multiple(kinds) => kinds
            .iter()
            .map(|kind| kind.to_string())
            .collect::<Vec<_>>()
            .join(" or "),
    }
}

/// Refuse a `$ref` that resolves to nothing, at any depth.
///
/// `jsonschema` 0.68, the version pinned in the workspace `Cargo.toml`, refuses
/// an unresolvable pointer under a keyword the selected draft uses. Under a
/// keyword the draft ignores, it builds the same dangling `$ref` without error,
/// so this walk stays for three reasons. It refuses any reference that is not
/// `#` (the document root, such as a nested `$ref: "#"`) or a `#/…` JSON
/// pointer into this document, so nothing can fetch a file or a URL. Its error
/// names the unresolved pointer. And it also walks the keywords the draft
/// ignores, so a dangling reference there is refused at load, except under the
/// instance-data keywords in `SCHEMA_DATA_KEYWORDS` (see the Draft 7 decision in
/// `docs/design/plugins/4_decisions.md`). The manifest's own `{ $ref: <path> }`
/// form is resolved against the plugin root before this runs.
fn refuse_unresolvable_refs(root: &Value, node: &Value) -> Result<(), String> {
    match node {
        Value::Object(fields) => {
            if let Some(reference) = fields.get("$ref").and_then(Value::as_str) {
                let Some(pointer) = reference.strip_prefix('#') else {
                    return Err(format!(
                        "the schema has a $ref to '{reference}'; a tool schema may only \
                         reference its own document with a '#/…' pointer"
                    ));
                };
                if !pointer.is_empty() && root.pointer(pointer).is_none() {
                    return Err(format!(
                        "the schema has a $ref to '{reference}', which resolves to nothing \
                         inside it"
                    ));
                }
            }
            for (key, value) in fields {
                if SCHEMA_DATA_KEYWORDS.contains(&key.as_str()) {
                    continue;
                }
                refuse_unresolvable_refs(root, value)?;
            }
            Ok(())
        }
        Value::Array(items) => items
            .iter()
            .try_for_each(|item| refuse_unresolvable_refs(root, item)),
        _ => Ok(()),
    }
}

/// Flatten the top-level `properties` of an object schema into parameters.
/// Nested shapes are kept as their outer type; `orbit tool run --input`
/// still accepts the full payload.
pub(crate) fn params_from_input_schema(schema: &Value) -> Vec<ToolParam> {
    let required = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return Vec::new();
    };
    properties
        .iter()
        .map(|(name, property)| ToolParam {
            name: name.clone(),
            description: property
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            param_type: param_type_for(property),
            required: required.iter().any(|entry| entry == name),
            enum_values: enum_values_for(property),
        })
        .collect()
}

fn enum_values_for(property: &Value) -> Vec<String> {
    property
        .get("enum")
        .or_else(|| property.get("items").and_then(|items| items.get("enum")))
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn param_type_for(property: &Value) -> String {
    if let Some(kind) = property.get("type").and_then(Value::as_str) {
        return match kind {
            "string" | "integer" | "number" | "boolean" | "array" | "object" => kind.to_string(),
            _ => "string".to_string(),
        };
    }
    let alternatives = property
        .get("anyOf")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .map(|entry| {
                    let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
                    let items = entry
                        .get("items")
                        .and_then(|items| items.get("type"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    (kind, items)
                })
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    match alternatives.as_slice() {
        [("array", "string"), ("string", _)] => "string_list".to_string(),
        [("object", _), ("array", "object")] => "object".to_string(),
        [("array", "object"), ("string", _)] => "object_list".to_string(),
        _ => "string".to_string(),
    }
}

/// The canonical object schema for a parameter list, as a manifest
/// `input_schema` value.
pub(crate) fn input_schema_from_params(tool_name: &str, params: &[ToolParam]) -> Value {
    let mut schema: Map<String, Value> = tool_input_schema_for(tool_name, params, true);
    // A manifest schema describes the plugin's contract, not the transport's
    // extra-key policy; the adapter re-applies that when it advertises.
    schema.remove("additionalProperties");
    Value::Object(schema)
}

/// Compile a plugin schema. A schema without `$schema`, with an unrecognized
/// one or with the versionless `json-schema.org/schema` URI keeps the Draft 7
/// semantics plugin manifests have always been checked against; a versioned
/// draft URI selects that draft.
pub(crate) fn compile_validator(
    schema: &Value,
) -> Result<jsonschema::Validator, jsonschema::ValidationError<'static>> {
    let draft = select_draft(schema);
    jsonschema::options().with_draft(draft).build(schema)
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

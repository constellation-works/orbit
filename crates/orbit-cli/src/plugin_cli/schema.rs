//! The schema-to-flag mapping behind `orbit <ns> <verb>` (design §4.6).
//!
//! One rule per JSON Schema shape, applied to the **top level** of a tool's
//! `input_schema` and nowhere deeper:
//!
//! | Property shape | Surface |
//! |---|---|
//! | `string` (with or without `enum`) | `--kebab-case <VALUE>`; an `enum` becomes clap's possible values |
//! | `integer` / `number` | `--kebab-case <N>`, parsed and sent as a JSON number; a `number` must be finite |
//! | `boolean` | `--kebab-case` (true), or `--kebab-case=<true\|false>` |
//! | `array` of `string` / `integer` / `number` | `--kebab-case <VALUE>`, repeat once per element |
//! | `object`, any other `array` (objects, booleans, untyped items), or an untyped property | `--kebab-case-json '<JSON>'` |
//! | named in `cli.positional` | the same value as a positional argument, in manifest order, alongside its ordinary `--kebab-case` flag; a JSON-shaped property keeps only its `--kebab-case-json` flag and has no positional form |
//!
//! `--input` / `--input-file` are always accepted and always win: a call
//! that passes either sends exactly that payload, so the long tail a flag
//! cannot express is never out of reach. Nothing here is marked required at
//! the clap level — the tool's own `input_schema` is the authority on what a
//! call must contain, and a flag marked required would make `--input` alone
//! unusable.
//!
//! A boolean's optional value must use `=` (`--kebab-case=false`); a bare
//! `--kebab-case value` never consumes `value` as the flag's own, so a
//! boolean followed by an unrelated positional parses both instead of the
//! positional being swallowed as the flag's value.

use clap::builder::PossibleValuesParser;
use clap::{Arg, ArgAction, ArgMatches};
use orbit_common::OrbitError;
use orbit_types::plugin::derive_plugin_cli_flag;
use serde_json::{Map, Value};

/// Flags this CLI owns on every plugin subcommand. A property with one of
/// these names keeps its place in the schema and stays reachable through
/// `--input`; it simply gets no flag of its own, because two meanings on one
/// spelling is worse than one missing shortcut.
pub(super) const RESERVED_FLAGS: &[&str] = &[
    "input",
    "input-file",
    "dry-run",
    "explain",
    "format",
    "root",
    "workspace",
    "help",
    "version",
];

/// How one top-level property reaches the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FlagKind {
    Str,
    Integer,
    Number,
    Bool,
    StrList,
    IntegerList,
    NumberList,
    /// Nested shapes: `--<name>-json '<JSON>'`.
    Json,
}

/// One derived argument: the property it fills and how it is spelled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DerivedArg {
    /// The schema property this fills.
    pub(super) property: String,
    /// Long name (`--<long>`), or the positional value name.
    pub(super) long: String,
    pub(super) kind: FlagKind,
    pub(super) description: String,
    pub(super) enum_values: Vec<String>,
    /// Promoted by `cli.positional`.
    pub(super) positional: bool,
}

/// A clap-internal id outside the namespace used by host-owned arguments.
///
/// The raw property remains the key written to tool input, while this prefix
/// prevents properties such as `input` and `root` from colliding with host
/// arguments whose long names differ after JSON-shape derivation. A property
/// promoted by `cli.positional` gets its own suffix, distinct from its
/// ordinary flag's id, because it keeps both forms.
fn clap_id(derived: &DerivedArg) -> String {
    if derived.positional {
        format!("plugin-input:{}:positional", derived.property)
    } else {
        format!("plugin-input:{}", derived.property)
    }
}

/// Derive every argument of one tool, positional ones first and in the order
/// `cli.positional` names them. A promoted property keeps its ordinary
/// `--kebab-case` flag too — the scaffold template and design §4.6 promise
/// both forms stay reachable, so a caller need not learn a different spelling
/// once a manifest author promotes a property.
pub(super) fn derive_args(input_schema: &Value, positional: &[String]) -> Vec<DerivedArg> {
    let Some(properties) = input_schema.get("properties").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut args: Vec<DerivedArg> = Vec::new();
    for name in positional {
        if let Some(property) = properties.get(name) {
            let mut arg = derive_one(name, property);
            // A nested shape has no readable positional form, so a manifest
            // that promotes one keeps only the `--<name>-json` flag, added
            // below with every other property.
            if arg.kind != FlagKind::Json {
                arg.positional = true;
                args.push(arg);
            }
        }
    }
    // JSON object storage preserves insertion order for plugin panel data,
    // but CLI flags keep their established alphabetical help order.
    let mut declared_properties = properties.iter().collect::<Vec<_>>();
    declared_properties.sort_unstable_by_key(|(name, _)| *name);
    for (name, property) in declared_properties {
        args.push(derive_one(name, property));
    }
    // A promoted property intentionally appears twice (its positional entry
    // above, its flag entry here) sharing one `long`; that pair is not the
    // ambiguity this guards against. Only a `long` claimed by more than one
    // *property* is ambiguous.
    let mut long_owners: std::collections::BTreeMap<String, std::collections::BTreeSet<String>> =
        std::collections::BTreeMap::new();
    for arg in &args {
        long_owners
            .entry(arg.long.clone())
            .or_default()
            .insert(arg.property.clone());
    }
    // Loading validates this shape, but an already-registered plugin from an
    // older host must never make clap reject every built-in command. Omit all
    // ambiguous or empty shortcuts; `--input` remains the lossless fallback.
    args.retain(|arg| {
        !arg.long.is_empty()
            && long_owners.get(&arg.long).map(|owners| owners.len()) == Some(1)
            && !RESERVED_FLAGS.contains(&arg.long.as_str())
    });
    args
}

fn derive_one(name: &str, property: &Value) -> DerivedArg {
    let kind = flag_kind(property);
    let long = derive_plugin_cli_flag(name, property);
    DerivedArg {
        property: name.to_string(),
        long,
        kind,
        description: property
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        enum_values: property
            .get("enum")
            .and_then(Value::as_array)
            .map(|values| {
                values
                    .iter()
                    .filter_map(|value| value.as_str().map(ToOwned::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        positional: false,
    }
}

fn flag_kind(property: &Value) -> FlagKind {
    match property.get("type").and_then(Value::as_str) {
        Some("string") => FlagKind::Str,
        Some("integer") => FlagKind::Integer,
        Some("number") => FlagKind::Number,
        Some("boolean") => FlagKind::Bool,
        Some("array") => match property
            .get("items")
            .and_then(|items| items.get("type"))
            .and_then(Value::as_str)
        {
            Some("string") => FlagKind::StrList,
            Some("integer") => FlagKind::IntegerList,
            Some("number") => FlagKind::NumberList,
            _ => FlagKind::Json,
        },
        _ => FlagKind::Json,
    }
}

/// The clap argument for one derived property.
pub(super) fn clap_arg(derived: &DerivedArg) -> Arg {
    let mut arg = Arg::new(clap_id(derived));
    if derived.positional {
        arg = arg.value_name(derived.long.to_uppercase()).required(false);
    } else {
        arg = arg
            .long(derived.long.clone())
            .value_name(match derived.kind {
                FlagKind::Json => "JSON",
                FlagKind::Bool => "BOOL",
                FlagKind::Integer | FlagKind::IntegerList => "N",
                FlagKind::Number | FlagKind::NumberList => "NUMBER",
                _ => "VALUE",
            });
    }
    let help = match derived.description.trim() {
        "" => fallback_help(derived),
        text => text.to_string(),
    };
    arg = arg.help(help);
    if matches!(derived.kind, FlagKind::Str | FlagKind::StrList) && !derived.enum_values.is_empty()
    {
        // An `enum` in the schema is the tool's own closed set, so clap
        // refuses an unknown value with the list rather than sending it to
        // the backend to be rejected there.
        arg = arg.value_parser(PossibleValuesParser::new(derived.enum_values.clone()));
        if matches!(derived.kind, FlagKind::StrList) && !derived.positional {
            arg = arg.action(ArgAction::Append);
        }
        return arg;
    }
    match derived.kind {
        FlagKind::Bool if !derived.positional => {
            // `--flag` means true; `--flag=<true|false>` sets it explicitly.
            // `require_equals` keeps the optional value from ever consuming
            // an unrelated token that happens to follow — a bare positional
            // included — so `--loud leakage` parses as `--loud` (true) plus
            // positional `leakage`, not `--loud leakage` as one flag value.
            arg.num_args(0..=1)
                .default_missing_value("true")
                .require_equals(true)
                .value_parser(clap::value_parser!(bool))
        }
        FlagKind::Bool => arg.value_parser(clap::value_parser!(bool)),
        FlagKind::Integer | FlagKind::IntegerList => {
            let arg = arg.value_parser(clap::value_parser!(i64));
            if matches!(derived.kind, FlagKind::IntegerList) && !derived.positional {
                arg.action(ArgAction::Append)
            } else {
                arg
            }
        }
        FlagKind::Number | FlagKind::NumberList => {
            let arg = arg.value_parser(finite_number);
            if matches!(derived.kind, FlagKind::NumberList) && !derived.positional {
                arg.action(ArgAction::Append)
            } else {
                arg
            }
        }
        FlagKind::StrList if !derived.positional => arg.action(ArgAction::Append),
        _ => arg,
    }
}

/// Fallback one-line help text when a plugin schema property omits
/// `description` (or leaves it blank), so its row still states what the flag
/// carries without duplicating any `enum` values the renderer appends.
fn fallback_help(derived: &DerivedArg) -> String {
    let kind = match derived.kind {
        FlagKind::Str => "String",
        FlagKind::Integer => "Integer",
        FlagKind::Number => "Number",
        FlagKind::Bool => "Boolean",
        FlagKind::StrList => "Repeatable string",
        FlagKind::IntegerList => "Repeatable integer",
        FlagKind::NumberList => "Repeatable number",
        FlagKind::Json => "JSON",
    };
    format!("{kind} value for `{}`", derived.property)
}

/// Parse a `number` argument, refusing what JSON cannot carry.
///
/// Rust's `f64` parser accepts `NaN`, `inf` and overflowing literals such as
/// `1e999` (which become infinite); none has a JSON number form, so passing
/// them through would drop or alter a value the caller explicitly supplied.
fn finite_number(raw: &str) -> Result<f64, String> {
    let value: f64 = raw.parse().map_err(|error| format!("{error}"))?;
    if value.is_finite() {
        Ok(value)
    } else {
        Err("not a finite number".to_string())
    }
}

/// The JSON form of one parsed `number`, refusing — never dropping — a value
/// with no JSON representation.
fn json_number(arg: &DerivedArg, value: f64) -> Result<Value, OrbitError> {
    serde_json::Number::from_f64(value)
        .map(Value::Number)
        .ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "{} (property `{}`) is not a finite number: {value}",
                display_name(arg),
                arg.property
            ))
        })
}

/// How a diagnostic names the argument the caller actually typed.
fn display_name(arg: &DerivedArg) -> String {
    if arg.positional {
        format!("<{}>", arg.long.to_uppercase())
    } else {
        format!("--{}", arg.long)
    }
}

/// Collect the parsed arguments into the tool input this call sends.
pub(super) fn input_from_matches(
    args: &[DerivedArg],
    matches: &ArgMatches,
) -> Result<Value, OrbitError> {
    let mut object = Map::new();
    for arg in args {
        let id = clap_id(arg);
        let value = match arg.kind {
            FlagKind::Str => matches
                .try_get_one::<String>(&id)
                .ok()
                .flatten()
                .map(|value| Value::String(value.clone())),
            FlagKind::Bool => matches
                .try_get_one::<bool>(&id)
                .ok()
                .flatten()
                .map(|value| Value::Bool(*value)),
            FlagKind::Integer => matches
                .try_get_one::<i64>(&id)
                .ok()
                .flatten()
                .map(|value| Value::Number((*value).into())),
            FlagKind::Number => matches
                .try_get_one::<f64>(&id)
                .ok()
                .flatten()
                .map(|value| json_number(arg, *value))
                .transpose()?,
            FlagKind::StrList => matches
                .try_get_many::<String>(&id)
                .ok()
                .flatten()
                .map(|values| {
                    Value::Array(values.map(|value| Value::String(value.clone())).collect())
                }),
            FlagKind::IntegerList => {
                matches
                    .try_get_many::<i64>(&id)
                    .ok()
                    .flatten()
                    .map(|values| {
                        Value::Array(values.map(|value| Value::Number((*value).into())).collect())
                    })
            }
            FlagKind::NumberList => matches
                .try_get_many::<f64>(&id)
                .ok()
                .flatten()
                .map(|values| {
                    values
                        .map(|value| json_number(arg, *value))
                        .collect::<Result<Vec<_>, _>>()
                        .map(Value::Array)
                })
                .transpose()?,
            FlagKind::Json => match matches.try_get_one::<String>(&id).ok().flatten() {
                Some(raw) => Some(serde_json::from_str(raw).map_err(|error| {
                    OrbitError::InvalidInput(format!("--{} is not valid JSON: {error}", arg.long))
                })?),
                None => None,
            },
        };
        if let Some(value) = value {
            // A promoted property has two entries (positional, then its
            // ordinary flag) sharing one key; the positional wins when both
            // were somehow given, matching argument order in `derive_args`.
            object.entry(arg.property.clone()).or_insert(value);
        }
    }
    Ok(Value::Object(object))
}

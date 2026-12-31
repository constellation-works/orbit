use orbit_core::app::config::{
    ConfigGetResult, ConfigKeyCatalog, ConfigKeysProfile, ConfigShowData,
};
use serde_json::{Value as JsonValue, json};
use std::path::Path;

use super::crew::crew_purposes_text;
use super::json::{effective_json, scoped_json};
use super::text::{
    config_show_block, effective_text, format_value_for_display, review_skip_view, review_switches,
    scoped_text,
};
use crate::output::common::payload::Payload;
use crate::output::common::table::{Column, Table};

/// How much of the config `orbit config show` lists.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfigShowDetail {
    /// Hide default-valued advanced keys, all-unset sections and the Paths,
    /// Crew purposes and Review summaries.
    Summary,
    /// List every key and every summary section.
    Full,
}

impl ConfigShowDetail {
    fn is_full(self) -> bool {
        self == Self::Full
    }
}

/// Build the payload for `orbit config show`.
pub(crate) fn show_payload(shown: ConfigShowData, detail: ConfigShowDetail) -> Payload {
    let all = detail.is_full();
    match shown {
        ConfigShowData::Effective {
            values,
            review,
            crew_purposes,
            review_skip_tags,
            roots,
        } => {
            let review = review_switches(review);
            let mut json = effective_json(&roots, &values);
            json["review"] = review.json;
            let review_skip = review_skip_view(&review_skip_tags);
            json["review_skip_tags"] = review_skip.json;
            let mut text = effective_text(&roots, &values, all);
            if all || !review_skip.text.is_empty() {
                text.push_str(&review_skip.text);
            }
            // Crew purposes and Review restate rows the sections above already
            // print. The default view omits them; `--all` and `--json` keep them.
            if all {
                text.push_str(&crew_purposes_text(&crew_purposes));
                text.push_str(&review.text);
            }
            json["crew_purposes"] = crew_purposes;
            Payload::blocks(json, vec![config_show_block(text)])
        }
        ConfigShowData::Scoped {
            store,
            snapshot,
            roots,
        } => {
            let settings = snapshot.all_values();
            Payload::blocks(
                scoped_json(&roots, &store, &snapshot, &settings),
                vec![config_show_block(scoped_text(
                    &roots, &store, &snapshot, &settings, all,
                ))],
            )
        }
    }
}

/// Build the payload for `orbit config get`.
pub(crate) fn get_payload(key: &str, result: ConfigGetResult) -> Payload {
    match result {
        ConfigGetResult::Effective { value } => {
            let text = format_value_for_display(&value);
            Payload::detail(
                json!({
                    "key": key,
                    "scope": "effective",
                    "value": value,
                }),
                text,
            )
        }
        ConfigGetResult::Scoped {
            scope,
            path,
            value,
            exists,
        } => {
            let path = match path {
                Some(path) => JsonValue::String(path.to_string_lossy().into_owned()),
                None => JsonValue::Null,
            };
            let text = format_value_for_display(&value);
            Payload::detail(
                json!({
                    "key": key,
                    "scope": scope,
                    "path": path,
                    "value": value,
                    "exists": exists,
                }),
                text,
            )
        }
    }
}

/// Build the payload for `orbit config set`.
pub(crate) fn set_payload(key: &str, scope: &str, path: &Path, warnings: &[String]) -> Payload {
    let warning = (!warnings.is_empty()).then(|| warnings.join("; "));
    let path = path.to_string_lossy().into_owned();
    let mut document = json!({ "key": key, "scope": scope, "path": path });
    if let Some(warning) = &warning {
        document["warning"] = json!(warning);
    }
    Payload::detail(
        document,
        format!(
            "set {key} ({scope} config: {path}){}",
            warning
                .map(|warning| format!("\nWarning: {warning}"))
                .unwrap_or_default()
        ),
    )
}

pub(crate) fn set_requested_payload(
    key: &str,
    scope: &str,
    path: &Path,
    request: &orbit_types::task::DecisionRequest,
    deduplicated: bool,
) -> Payload {
    let path = path.to_string_lossy().into_owned();
    let document = json!({
        "key": key,
        "scope": scope,
        "path": path,
        "outcome": "requested",
        "request_id": request.id,
        "task_id": request.task_id,
        "deduplicated": deduplicated,
    });
    Payload::detail(
        document,
        format!(
            "requested human authorization for {key} ({scope} config: {path}, unchanged)\n\
             Decision request: {} (task {}) — answer with `orbit decision answer {} grant` or `reject`",
            request.id, request.task_id, request.id
        ),
    )
}

/// Build the payload for `orbit config keys`.
pub(crate) fn keys_payload(catalog: &ConfigKeyCatalog) -> Payload {
    let document = catalog.json(ConfigKeysProfile::Cli).clone();
    let keys = document["keys"].as_array().cloned().unwrap_or_default();
    // TYPE and SECTION are optional under width pressure; KEY stays whole.
    let mut table = Table::new(vec![
        Column::new("KEY").fixed(),
        Column::new("TYPE").fixed().optional(),
        Column::new("SECTION").fixed().optional(),
        Column::new("DESCRIPTION"),
        Column::new("ALLOWED"),
    ])
    .empty_message("no config keys registered");

    for entry in catalog.entries() {
        let allowed = entry.allowed_summary.as_deref().unwrap_or_default();
        table.add_row(vec![
            entry.key,
            entry.value_type,
            entry.section,
            entry.description,
            allowed,
        ]);
    }

    Payload::enveloped_list(document, keys, table)
}

/// Build the payload for `orbit config path`.
pub(crate) fn path_payload(path: &Path) -> Payload {
    let path = path.to_string_lossy().into_owned();
    Payload::detail(json!({ "path": path }), path.clone())
}
